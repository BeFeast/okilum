//! Opt-in in-place Replace for page operations (#3410, PDF tool slice S3b).
//!
//! Page operations publish new files by default ([`crate::PageOpOutput::write`]).
//! Replace writes the result over the source instead, so it is refused by
//! default and allowed only when nothing the rewrite drops or invalidates is
//! in the source, and only for the exact file and revision the operation read:
//!
//! 1. **Binding.** [`BoundSource::read`] records the path, the file identity
//!    from the read handle (Unix device/inode; Windows volume serial and full
//!    `FileIdInfo`), the folder chain and the exact bytes. [`prepare_replace`]
//!    runs the operation on those bytes, and [`ReplacePlan::replace`] writes
//!    only to that path, only while the same file with the same bytes is
//!    there; the handle the safe writer prepares through is checked against
//!    the bound identity. Merge and split have no in-place form: their
//!    output is never bound to one source.
//! 2. **Refusal before staging.** A signature, signature field, usage right
//!    or uncertain signed status ([`crate::signatures::scan_signatures`]),
//!    unsupported catalog entries, document information besides producer,
//!    creator and dates, dropped structure ([`Dropped`]), and internal links
//!    that cannot be remapped refuse the plan. Links to removed pages are
//!    removed and reported in [`Dropped::internal_links`].
//! 3. **Verification before publish.** The staged file is reopened by PDFium
//!    and by lopdf (independent parser). Every page must keep its text,
//!    `/Rotate`, ink, effective (inherited) MediaBox, CropBox and Resources,
//!    and render like its source page over the whole MediaBox, so a change
//!    outside the CropBox, or with identical ink, is caught.
//! 4. **Publication.** The S2 atomic exchange with a retained
//!    `.okilum-save-*` backup. A refusal, failed check or cancel leaves the
//!    original byte-identical and creates no replacement or backup.

use crate::catalog::{self, replacement};
use crate::engine::{with_engine, Engine};
use crate::output::{replace_bound, BoundSource, OutputCheck, OutputError, PublishedOutput};
use crate::pages::{
    check_pages_against, delete, render_page_sized, reorder, rotate, Dropped, OpControl,
    PageOpError, PageOpOutput, Rotation, IMPORT_CHUNK_PAGES,
};
use crate::signatures::{decoded, resolve, scan_signatures, value, SignatureScan};
use crate::PdfDocument;
use lopdf::{Dictionary, Document, Object};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

/// A page operation that can replace its source in place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageEdit {
    /// Remove the listed zero-based pages ([`crate::delete`]).
    Delete(Vec<usize>),
    /// `order[i]` is the source page shown at position `i` ([`crate::reorder`]).
    Reorder(Vec<usize>),
    /// Turn the listed pages ([`crate::rotate`]).
    Rotate(Vec<usize>, Rotation),
}

/// Why Replace is refused for this source. Nothing was staged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplaceRefusal {
    /// A signature, signature field or usage right would be invalidated, or
    /// the signed status cannot be determined.
    Signatures(SignatureScan),
    /// Catalog entries the rewritten file would not keep.
    CatalogData(Vec<String>),
    /// Document information entries the rewritten file would not keep.
    DocumentInfo(Vec<String>),
    /// Structure the new catalog drops (see [`Dropped`]).
    Structure(Dropped),
    /// Internal links whose target page stays but which the import lost.
    UnmappedLinks(usize),
    /// The source's page attributes cannot be read independently.
    Unreadable(String),
}

impl std::fmt::Display for ReplaceRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Signatures(SignatureScan::Uncertain(why)) => write!(
                f,
                "cannot tell whether the PDF is signed ({why}); save a new copy instead"
            ),
            Self::Signatures(_) => f.write_str(
                "the PDF has a signature, signature field or usage rights that replacing it would invalidate; save a new copy instead",
            ),
            Self::CatalogData(keys) => write!(
                f,
                "replacing would drop document data ({}); save a new copy instead",
                keys.join(", ")
            ),
            Self::DocumentInfo(keys) => write!(
                f,
                "replacing would drop document properties ({}); save a new copy instead",
                keys.join(", ")
            ),
            Self::Structure(_) => f.write_str(
                "replacing would drop bookmarks, forms, attachments, tags, page labels or properties; save a new copy instead",
            ),
            Self::UnmappedLinks(n) => write!(
                f,
                "{n} internal link(s) would stop working; save a new copy instead"
            ),
            Self::Unreadable(why) => write!(f, "the PDF's pages cannot be checked: {why}"),
        }
    }
}

/// Why an in-place Replace did not happen. The original is unchanged.
#[derive(Debug)]
pub enum ReplaceError {
    Refused(ReplaceRefusal),
    /// The operation failed or was cancelled ([`PageOpError::Cancelled`]).
    PageOp(PageOpError),
    /// Staging, verification or publication failed, or the source changed.
    Output(OutputError),
}

impl std::fmt::Display for ReplaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(refusal) => refusal.fmt(f),
            Self::PageOp(error) => error.fmt(f),
            Self::Output(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ReplaceError {}

impl From<PageOpError> for ReplaceError {
    fn from(error: PageOpError) -> Self {
        Self::PageOp(error)
    }
}

/// Effective page attributes after inheritance through the page tree.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PageAttrs {
    pub(crate) media: [f32; 4],
    pub(crate) crop: [f32; 4],
    pub(crate) rotate: u16,
    pub(crate) resources: bool,
}

/// A downsampled render over the whole MediaBox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Thumb {
    width: u32,
    height: u32,
    cells: Vec<[u8; 3]>,
}

/// What output page `i` must be, taken from its source page.
#[derive(Debug, Clone)]
struct Expected {
    attrs: PageAttrs,
    thumb: Thumb,
}

/// A verified-in-memory page operation bound to its source, ready to
/// replace it. Holds no file open; [`ReplacePlan::replace`] re-checks the
/// binding.
pub struct ReplacePlan<'s> {
    source: &'s BoundSource,
    output: PageOpOutput,
    expected: Vec<Expected>,
}

impl std::fmt::Debug for ReplacePlan<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReplacePlan")
            .field("source", &self.source)
            .field("pages", &self.output.pages.len())
            .field("dropped", &self.output.dropped)
            .finish_non_exhaustive()
    }
}

/// Run `edit` on `source`'s bound bytes and check that Replace may write the
/// result over it. Refusals happen here, before anything is staged.
pub fn prepare_replace<'s>(
    source: &'s BoundSource,
    edit: &PageEdit,
    control: &mut OpControl<'_>,
) -> Result<ReplacePlan<'s>, ReplaceError> {
    let bytes = source.bytes();
    let scan = scan_signatures(bytes);
    if !scan.is_clean() {
        return Err(ReplaceError::Refused(ReplaceRefusal::Signatures(scan)));
    }
    let document = Document::load_mem(bytes)
        .map_err(|error| ReplaceError::Refused(ReplaceRefusal::Unreadable(error.to_string())))?;
    refuse_catalog_data(&document)?;
    let source_attrs = page_attrs(&document)
        .map_err(|why| ReplaceError::Refused(ReplaceRefusal::Unreadable(why)))?;

    let mut output = match edit {
        PageEdit::Delete(pages) => delete(bytes.to_vec(), pages, control)?,
        PageEdit::Reorder(order) => reorder(bytes.to_vec(), order, control)?,
        PageEdit::Rotate(pages, rotation) => rotate(bytes.to_vec(), pages, *rotation, control)?,
    };
    let map = page_map(edit, source_attrs.len());
    let order: Vec<_> = map.iter().map(|&(page, _)| page).collect();
    output.bytes = replacement::finish(&document, output.bytes, &order)
        .map_err(|key| catalog_refusal(vec![String::from_utf8_lossy(key).into_owned()]))?;
    let catalog = document.catalog().map_err(unreadable)?;
    let names = value(&document, catalog, b"Names").and_then(|object| object.as_dict().ok());
    // Clear a PDFium drop report only after the corresponding lopdf entry was restored.
    output.dropped.outlines &= !catalog.has(b"Outlines");
    output.dropped.attachments &= !names.is_some_and(|names| names.has(b"EmbeddedFiles"));
    output.dropped.xmp_metadata &= !catalog.has(b"Metadata");
    let structure = Dropped {
        internal_links: 0,
        unmapped_links: 0,
        ..output.dropped
    };
    if !structure.is_empty() {
        return Err(ReplaceError::Refused(ReplaceRefusal::Structure(
            output.dropped,
        )));
    }
    if output.dropped.unmapped_links > 0 {
        return Err(ReplaceError::Refused(ReplaceRefusal::UnmappedLinks(
            output.dropped.unmapped_links,
        )));
    }

    let rebuilt = Document::load_mem(&output.bytes).map_err(unreadable)?;
    let rebuilt_catalog = rebuilt.catalog().map_err(unreadable)?;
    let missing: Vec<_> = catalog
        .iter()
        .filter(|(key, _)| !rebuilt_catalog.has(key))
        .map(|(key, _)| String::from_utf8_lossy(key).into_owned())
        .collect();
    if !missing.is_empty() {
        return Err(catalog_refusal(missing));
    }
    replacement::check_links(&document, &rebuilt, &order, output.dropped.internal_links)
        .map_err(unreadable)?;
    let scratch = scratch_document(bytes)?;
    if map.len() != output.pages.len() || source_attrs.len() != scratch.sizes().len() {
        return Err(ReplaceError::Refused(ReplaceRefusal::Unreadable(
            "lopdf and PDFium disagree on the page count".into(),
        )));
    }
    let mut expected = Vec::with_capacity(map.len());
    for chunk in map.chunks(IMPORT_CHUNK_PAGES) {
        control.check()?;
        for &(page, turns) in chunk {
            let attrs = source_attrs[page];
            let thumb = thumb_of(&scratch, page, attrs.media, turns)
                .ok_or(ReplaceError::PageOp(PageOpError::Engine))?;
            expected.push(Expected {
                attrs: PageAttrs {
                    rotate: (attrs.rotate / 90 + turns) % 4 * 90,
                    ..attrs
                },
                thumb,
            });
        }
    }
    control.check()?;
    Ok(ReplacePlan {
        source,
        output,
        expected,
    })
}

impl ReplacePlan<'_> {
    /// The operation's result, including what it reports as dropped
    /// (links to removed pages in [`Dropped::internal_links`]).
    pub fn output(&self) -> &PageOpOutput {
        &self.output
    }

    /// Stage, verify and atomically publish the result over the bound source.
    /// The displaced original is kept as the returned backup.
    pub fn replace(self, control: &mut OpControl<'_>) -> Result<PublishedOutput, ReplaceError> {
        self.replace_with(control, |source, bytes, check| {
            replace_bound(source, bytes, check)
        })
    }

    pub(crate) fn replace_with(
        self,
        control: &mut OpControl<'_>,
        publish: impl FnOnce(
            &BoundSource,
            &[u8],
            OutputCheck<'_>,
        ) -> Result<PublishedOutput, OutputError>,
    ) -> Result<PublishedOutput, ReplaceError> {
        control.check()?;
        let cancel = control.cancel_flag();
        let pages = &self.output.pages;
        let expected = &self.expected;
        let check = OutputCheck::new().expected_pages(pages.len());
        let check = match cancel {
            Some(flag) => check.with_cancel(flag),
            None => check,
        };
        let check = check.with_post_condition(move |verified| {
            check_pages_against(verified.document, Some(verified.page_ink), pages)?;
            verify_attrs_and_renders(verified.bytes, expected, cancel)
        });
        match publish(self.source, &self.output.bytes, check) {
            Ok(published) => Ok(published),
            Err(OutputError::Cancelled) => Err(ReplaceError::PageOp(PageOpError::Cancelled)),
            Err(OutputError::VerificationFailed(_)) if is_set(cancel) => {
                Err(ReplaceError::PageOp(PageOpError::Cancelled))
            }
            Err(error) => Err(ReplaceError::Output(error)),
        }
    }
}

fn is_set(flag: Option<&AtomicBool>) -> bool {
    flag.is_some_and(|flag| flag.load(Ordering::Relaxed))
}

/// Document information that is allowed to be regenerated.
const REGENERATED_INFO_KEYS: [&[u8]; 4] = [b"Producer", b"Creator", b"CreationDate", b"ModDate"];

fn unreadable(why: impl ToString) -> ReplaceError {
    ReplaceError::Refused(ReplaceRefusal::Unreadable(why.to_string()))
}

fn catalog_refusal(keys: Vec<String>) -> ReplaceError {
    ReplaceError::Refused(ReplaceRefusal::CatalogData(keys))
}

fn refuse_catalog_data(document: &Document) -> Result<(), ReplaceError> {
    let catalog = document.catalog().map_err(unreadable)?;
    let mut extra: Vec<_> = catalog
        .iter()
        .filter(|(key, _)| {
            let key = decoded(key);
            !matches!(key.as_slice(), b"Type" | b"Pages" | b"OCProperties")
                && !catalog::COPIED_KEYS.contains(&key.as_slice())
                && !replacement::KEPT_KEYS.contains(&key.as_slice())
        })
        .map(|(key, _)| String::from_utf8_lossy(&decoded(key)).into_owned())
        .collect();
    if let Ok(preferences) = catalog.get(b"ViewerPreferences") {
        let preferences = resolve(document, preferences)
            .and_then(|o| o.as_dict().ok())
            .ok_or_else(|| catalog_refusal(vec!["ViewerPreferences".into()]))?;
        if preferences.has(b"PrintPageRange") {
            extra.push("ViewerPreferences/PrintPageRange".into());
        }
    }
    if !extra.is_empty() {
        extra.sort();
        return Err(catalog_refusal(extra));
    }
    if let Ok(info) = document.trailer.get(b"Info") {
        let info = resolve(document, info)
            .and_then(|o| o.as_dict().ok())
            .ok_or_else(|| unreadable("invalid document information dictionary"))?;
        let mut extra: Vec<_> = info
            .iter()
            .filter(|(key, _)| !REGENERATED_INFO_KEYS.contains(&decoded(key).as_slice()))
            .map(|(key, _)| String::from_utf8_lossy(&decoded(key)).into_owned())
            .collect();
        if !extra.is_empty() {
            extra.sort();
            return Err(ReplaceError::Refused(ReplaceRefusal::DocumentInfo(extra)));
        }
    }
    Ok(())
}

/// `(source page, extra quarter turns)` for every output page of `edit`.
fn page_map(edit: &PageEdit, count: usize) -> Vec<(usize, u16)> {
    match edit {
        PageEdit::Delete(pages) => {
            let removed: HashSet<usize> = pages.iter().copied().collect();
            (0..count)
                .filter(|page| !removed.contains(page))
                .map(|page| (page, 0))
                .collect()
        }
        PageEdit::Reorder(order) => order.iter().map(|&page| (page, 0)).collect(),
        PageEdit::Rotate(pages, rotation) => {
            let turns = rotation.apply(0) / 90;
            let turned: HashSet<usize> = pages.iter().copied().collect();
            (0..count)
                .map(|page| (page, if turned.contains(&page) { turns } else { 0 }))
                .collect()
        }
    }
}

/// A render-only copy: crop boxes are widened on it, never on a copy that
/// is imported from or published.
fn scratch_document(bytes: &[u8]) -> Result<PdfDocument, ReplaceError> {
    PdfDocument::open(bytes.to_vec(), None)
        .map_err(|error| ReplaceError::PageOp(PageOpError::Open { source: 0, error }))
}

/// Effective MediaBox, CropBox, `/Rotate` and Resources of every page, as
/// lopdf (independent of PDFium) reads them through the page tree.
pub(crate) fn page_attrs(document: &Document) -> Result<Vec<PageAttrs>, String> {
    document
        .get_pages()
        .into_iter()
        .map(|(number, id)| {
            let page = document
                .get_dictionary(id)
                .map_err(|error| format!("page {number}: {error}"))?;
            let media = inherited(document, page, b"MediaBox")
                .and_then(rect)
                .ok_or_else(|| format!("page {number} has no valid MediaBox"))?;
            let crop = match inherited(document, page, b"CropBox") {
                None => media,
                Some(object) => {
                    let crop = rect(object)
                        .ok_or_else(|| format!("page {number} has an invalid CropBox"))?;
                    // Readers clip the CropBox to the MediaBox.
                    [
                        crop[0].max(media[0]),
                        crop[1].max(media[1]),
                        crop[2].min(media[2]),
                        crop[3].min(media[3]),
                    ]
                }
            };
            let rotate = match inherited(document, page, b"Rotate") {
                None => 0,
                Some(object) => {
                    let degrees = object
                        .as_i64()
                        .map_err(|_| format!("page {number} has an invalid /Rotate"))?;
                    if degrees % 90 != 0 {
                        return Err(format!("page {number} has /Rotate {degrees}"));
                    }
                    degrees.rem_euclid(360) as u16
                }
            };
            let resources = inherited(document, page, b"Resources")
                .is_some_and(|object| object.as_dict().is_ok());
            Ok(PageAttrs {
                media,
                crop,
                rotate,
                resources,
            })
        })
        .collect()
}

/// `key` on `page` or the nearest `/Parent` that has it.
fn inherited<'d>(document: &'d Document, page: &'d Dictionary, key: &[u8]) -> Option<&'d Object> {
    let mut node = page;
    let mut seen = HashSet::new();
    for _ in 0..64 {
        if let Some(found) = value(document, node, key) {
            return Some(found);
        }
        let parent = node.get(b"Parent").ok()?;
        if let Ok(id) = parent.as_reference() {
            if !seen.insert(id) {
                return None;
            }
        }
        node = resolve(document, parent)?.as_dict().ok()?;
    }
    None
}

fn rect(object: &Object) -> Option<[f32; 4]> {
    let Object::Array(items) = object else {
        return None;
    };
    let numbers: Vec<f32> = items
        .iter()
        .map(|item| match item {
            Object::Integer(i) => Some(*i as f32),
            Object::Real(r) => Some(*r),
            _ => None,
        })
        .collect::<Option<_>>()?;
    let [a, b, c, d] = numbers.as_slice() else {
        return None;
    };
    Some([a.min(*c), b.min(*d), a.max(*c), b.max(*d)])
}

const THUMB_CELL: u32 = 4;
/// A cell differs when a channel average moves more than this.
const THUMB_TOLERANCE: u8 = 24;

/// Render page `index` of `document` over `media` (the crop box widened to
/// the MediaBox on this render-only copy) with `turns` extra quarter turns.
fn thumb_of(document: &PdfDocument, index: usize, media: [f32; 4], turns: u16) -> Option<Thumb> {
    let id = document.id();
    with_engine(move |engine| widened_thumb(engine, id, index, media, turns))
        .ok()
        .flatten()
}

fn widened_thumb(
    engine: &Engine,
    id: u64,
    index: usize,
    [left, bottom, right, top]: [f32; 4],
    turns: u16,
) -> Option<Thumb> {
    // Set the box in one load and render in a fresh one, so the render reads
    // the page dimensions from the widened box.
    engine.page(id, index, |page, api, _| unsafe {
        api.FPDFPage_SetCropBox(page, left, bottom, right, top);
    })?;
    let (width, height, bgra) =
        render_page_sized(engine, id, index, turns, crate::output::VERIFY_RENDER_WIDTH)?;
    Some(downsample(width, height, &bgra))
}

fn downsample(width: u32, height: u32, bgra: &[u8]) -> Thumb {
    let cols = width.div_ceil(THUMB_CELL);
    let rows = height.div_ceil(THUMB_CELL);
    let mut sums = vec![[0u32; 4]; (cols * rows) as usize];
    for y in 0..height {
        for x in 0..width {
            let at = ((y * width + x) * 4) as usize;
            let cell = &mut sums[((y / THUMB_CELL) * cols + x / THUMB_CELL) as usize];
            for channel in 0..3 {
                cell[channel] += u32::from(bgra[at + channel]);
            }
            cell[3] += 1;
        }
    }
    Thumb {
        width,
        height,
        cells: sums
            .into_iter()
            .map(|[b, g, r, n]| {
                let n = n.max(1);
                [(b / n) as u8, (g / n) as u8, (r / n) as u8]
            })
            .collect(),
    }
}

/// Cells that differ, or `None` when the renders have different sizes.
fn thumb_difference(want: &Thumb, got: &Thumb) -> Option<usize> {
    if want.width != got.width || want.height != got.height {
        return None;
    }
    Some(
        want.cells
            .iter()
            .zip(&got.cells)
            .filter(|(a, b)| (0..3).any(|c| a[c].abs_diff(b[c]) > THUMB_TOLERANCE))
            .count(),
    )
}

fn same_rect(a: [f32; 4], b: [f32; 4]) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() <= 0.01)
}

/// Check the staged bytes with lopdf (attributes) and a widened PDFium
/// render of every page against its source page.
fn verify_attrs_and_renders(
    bytes: &[u8],
    expected: &[Expected],
    cancel: Option<&AtomicBool>,
) -> Result<(), String> {
    let document = Document::load_mem(bytes)
        .map_err(|error| format!("lopdf could not reopen the output: {error}"))?;
    let attrs = page_attrs(&document)?;
    if attrs.len() != expected.len() {
        return Err(format!(
            "lopdf reads {} pages, expected {}",
            attrs.len(),
            expected.len()
        ));
    }
    let scratch = PdfDocument::open(bytes.to_vec(), None)
        .map_err(|error| format!("PDFium could not reopen the output: {error:?}"))?;
    for (index, (got, want)) in attrs.iter().zip(expected).enumerate() {
        if is_set(cancel) {
            return Err("cancelled".into());
        }
        let page = index + 1;
        if !same_rect(got.media, want.attrs.media) {
            return Err(format!(
                "page {page} has MediaBox {:?}, its source page {:?}",
                got.media, want.attrs.media
            ));
        }
        if !same_rect(got.crop, want.attrs.crop) {
            return Err(format!(
                "page {page} has CropBox {:?}, its source page {:?}",
                got.crop, want.attrs.crop
            ));
        }
        if got.rotate != want.attrs.rotate {
            return Err(format!(
                "page {page} has effective /Rotate {}, expected {}",
                got.rotate, want.attrs.rotate
            ));
        }
        if want.attrs.resources && !got.resources {
            return Err(format!("page {page} lost its Resources"));
        }
        let thumb = thumb_of(&scratch, index, got.media, 0)
            .ok_or_else(|| format!("page {page} cannot be rendered"))?;
        match thumb_difference(&want.thumb, &thumb) {
            None => return Err(format!("page {page} renders at a different size")),
            Some(cells) if cells * 100 > want.thumb.cells.len() => {
                return Err(format!(
                    "page {page} renders differently from its source page ({cells} of {} cells)",
                    want.thumb.cells.len()
                ));
            }
            Some(_) => {}
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "replace_tests.rs"]
mod tests;
