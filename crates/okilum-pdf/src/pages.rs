//! Page operations (#3373, PDF tool slice S3): merge, split, extract,
//! reorder, rotate and delete pages.
//!
//! Every operation is a pure function from source bytes to a
//! [`PageOpOutput`] in memory: it writes no files. The output carries the
//! expected text and `/Rotate` of every page, taken from the source pages, and
//! [`PageOpOutput::write`] publishes it through the safe output writer (S2),
//! which re-opens the staged file and checks every page against that
//! expectation before the file appears.
//!
//! Every operation imports pages into a fresh document. PDFium resolves
//! inherited page attributes during import. PDFium's new catalog carries
//! none of the source catalog's entries; the catalog writer
//! ([`crate::catalog`], #3411) then appends an incremental update that keeps
//! layers (`/OCProperties`, with groups remapped and page `/Properties`
//! rebuilt), relinks internal links PDFium could not remap, and keeps
//! `/Lang`, `/ViewerPreferences` and `/OutputIntents`.
//! [`PageOpOutput::dropped`] reports what is still lost, such as bookmarks,
//! forms and XMP metadata.
//!
//! Optional content (layers) is the one catalog entry whose loss can change
//! what a page shows: without `/OCProperties` PDFium, like other readers,
//! draws every layer. A source whose layers the writer cannot keep exactly
//! (lopdf cannot read it, or an imported page does not match its source
//! page) is refused with [`PageOpError::OptionalContent`].
//!
//! Encrypted sources, including owner-password-only files that open without
//! a password, are refused with [`PageOpError::Encrypted`]: a new document
//! would silently drop their protection. Saving an unlocked copy first is a
//! separate, explicit step (S4).
//!
//! Long operations report [`Progress`] and check a cancel flag between
//! engine jobs of at most [`IMPORT_CHUNK_PAGES`] pages, so viewer renders can
//! interleave on the single PDFium thread.

use crate::catalog::{
    self, CatalogError, CatalogPlan, PartSource, Relink, COPIED_KEYS, RELINK_KEY,
};
use crate::doc::{OpenError, PdfDocument};
use crate::engine::{with_engine, Engine};
use crate::output::{
    ink_pixels, write_output, OutputCheck, OutputError, OutputTarget, PublishedOutput,
    VERIFY_RENDER_WIDTH,
};
use crate::render::{bitmap_size, PageSize};
use crate::save::{save_as_copy, save_with, FPDF_NO_INCREMENTAL};
use crate::signatures::{signature_status, SignatureStatus};
use pdfium_render::prelude::{
    PdfiumLibraryBindings, FPDF_ANNOTATION, FPDF_DOCUMENT, FPDF_TEXTPAGE,
};
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::ffi::{c_int, c_ulong};
use std::num::NonZeroUsize;
use std::ops::Range;
use std::path::Path;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Pages imported per engine job. Each job is one `FPDF_ImportPagesByIndex`
/// call; resources shared by pages of one source are copied once per call.
pub const IMPORT_CHUNK_PAGES: usize = 32;

/// `PDFACTION_GOTO` from `fpdf_doc.h`.
const PDFACTION_GOTO: c_ulong = 1;

/// A clockwise turn added to a page's current `/Rotate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rotation {
    Clockwise90,
    Rotate180,
    CounterClockwise90,
}

impl Rotation {
    fn quarter_turns(self) -> u16 {
        match self {
            Self::Clockwise90 => 1,
            Self::Rotate180 => 2,
            Self::CounterClockwise90 => 3,
        }
    }

    /// `degrees` (a multiple of 90) turned by this rotation, in `0..360`.
    pub fn apply(self, degrees: u16) -> u16 {
        (degrees / 90 + self.quarter_turns()) % 4 * 90
    }
}

/// Pages finished out of the operation's total.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub done: usize,
    pub total: usize,
}

/// Progress callback and cancel flag for one operation. Both are optional;
/// the callback runs on the calling thread, between engine jobs.
#[derive(Default)]
pub struct OpControl<'a> {
    cancel: Option<&'a AtomicBool>,
    progress: Option<Box<dyn FnMut(Progress) + 'a>>,
}

impl<'a> OpControl<'a> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Stop with [`PageOpError::Cancelled`] once `flag` is set.
    pub fn with_cancel(mut self, flag: &'a AtomicBool) -> Self {
        self.cancel = Some(flag);
        self
    }

    pub fn with_progress(mut self, f: impl FnMut(Progress) + 'a) -> Self {
        self.progress = Some(Box::new(f));
        self
    }

    /// The cancel flag, for checks that run outside an engine job.
    pub(crate) fn cancel_flag(&self) -> Option<&'a AtomicBool> {
        self.cancel
    }

    pub(crate) fn check(&self) -> Result<(), PageOpError> {
        match self.cancel {
            Some(flag) if flag.load(Ordering::Relaxed) => Err(PageOpError::Cancelled),
            _ => Ok(()),
        }
    }

    fn report(&mut self, done: usize, total: usize) {
        if let Some(progress) = self.progress.as_mut() {
            progress(Progress { done, total });
        }
    }
}

/// Why a page operation produced no output. Nothing is written in any case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageOpError {
    /// Source `source` (index into the inputs) could not be opened.
    Open {
        source: usize,
        error: OpenError,
    },
    /// Source `source` is encrypted or restricted. Save an unlocked copy first.
    Encrypted {
        source: usize,
    },
    /// Source `source` has optional content (layers) that the new file
    /// cannot keep exactly, so page operations refuse it.
    OptionalContent {
        source: usize,
    },
    /// A zero-based page index outside `0..pages`.
    PageOutOfRange {
        source: usize,
        page: usize,
        pages: usize,
    },
    /// The same zero-based page was named twice.
    DuplicatePage {
        page: usize,
    },
    /// A reorder must name every page exactly once.
    NotAPermutation {
        pages: usize,
        given: usize,
    },
    /// No pages were selected (an empty list, range or source list).
    EmptySelection,
    /// A delete would leave a document without pages.
    WouldRemoveAllPages,
    Cancelled,
    /// PDFium failed to import, edit or save, or the engine is unavailable.
    Engine,
}

impl std::fmt::Display for PageOpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Open { source, error } => {
                write!(f, "file {} cannot be opened: {error:?}", source + 1)
            }
            Self::Encrypted { source } => write!(
                f,
                "file {} is password-protected or restricted; save an unlocked copy first",
                source + 1
            ),
            Self::OptionalContent { source } => write!(
                f,
                "file {} has layers (optional content) that page operations cannot keep",
                source + 1
            ),
            Self::PageOutOfRange {
                source,
                page,
                pages,
            } => write!(
                f,
                "file {} has {pages} pages; there is no page {}",
                source + 1,
                page + 1
            ),
            Self::DuplicatePage { page } => write!(f, "page {} is listed twice", page + 1),
            Self::NotAPermutation { pages, given } => write!(
                f,
                "a new page order must list all {pages} pages once; {given} were given"
            ),
            Self::EmptySelection => f.write_str("no pages were selected"),
            Self::WouldRemoveAllPages => f.write_str("a PDF must keep at least one page"),
            Self::Cancelled => f.write_str("cancelled"),
            Self::Engine => f.write_str("the PDF engine failed"),
        }
    }
}

impl std::error::Error for PageOpError {}

/// Document-level structure of a source that an assembled output does not keep.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Dropped {
    /// A source had outlines (bookmarks).
    pub outlines: bool,
    /// A source had an AcroForm or XFA form. Its widgets keep their
    /// appearance on the page but are no longer fillable fields.
    pub form: bool,
    /// The new document may drop digital signatures from a source.
    pub signatures: bool,
    /// A source had embedded files.
    pub attachments: bool,
    /// A source was a tagged PDF (structure tree for accessibility).
    pub tagged: bool,
    /// A source had page labels (custom page numbering).
    pub page_labels: bool,
    /// A source had a title, author, subject or keywords in its document
    /// information.
    pub metadata: bool,
    /// A source had XMP metadata (catalog `/Metadata`). It describes the
    /// source document, so a new file does not keep it.
    pub xmp_metadata: bool,
    /// A source's `/Lang` (natural language) was not kept: merged sources
    /// disagree on it, or the source could not be read independently.
    pub lang: bool,
    /// A source's `/ViewerPreferences` were not kept (as `lang`).
    pub viewer_preferences: bool,
    /// A source's `/OutputIntents` (colour characterisation) were not kept
    /// (as `lang`).
    pub output_intents: bool,
    /// Links to a page of the same document that lead nowhere in the output:
    /// their target page is not in it, or PDFium's import could not remap
    /// them (see `docs/pdf-tool.md`).
    pub internal_links: usize,
    /// The part of `internal_links` whose target page is in the output but
    /// whose link PDFium's import could not remap (a target in another
    /// import chunk, or a link cycle). A new file keeps such a link through
    /// the catalog writer's relink (then it is not in `internal_links`);
    /// in-place Replace still refuses these (#3420).
    pub unmapped_links: usize,
    /// Link annotations with no action and no destination that could not be
    /// matched to their source annotation and were removed. Matched ones
    /// are kept as they are.
    pub inert_links: usize,
}

impl Dropped {
    /// Nothing was lost.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// What an output page must show, taken from its source page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedPage {
    /// The page text as PDFium extracts it.
    pub text: String,
    /// `/Rotate` in clockwise degrees, `0`, `90`, `180` or `270`.
    pub rotation: u16,
    /// Non-white pixels of the page rendered as the output shows it, at the
    /// safe writer's verification width (see [`crate::VerifiedPdf::page_ink`]).
    pub ink: usize,
}

/// A page operation's result, in memory until [`PageOpOutput::write`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageOpOutput {
    pub bytes: Vec<u8>,
    /// One entry per output page, in order.
    pub pages: Vec<ExpectedPage>,
    pub dropped: Dropped,
}

impl PageOpOutput {
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Post-write verification for this output: the reopened file has the
    /// expected page count, and every page the expected text, `/Rotate` and
    /// ink.
    pub fn output_check(&self) -> OutputCheck<'_> {
        OutputCheck::new()
            .expected_pages(self.pages.len())
            .with_post_condition(move |verified| {
                check_pages_against(verified.document, Some(verified.page_ink), &self.pages)
            })
    }

    /// Publish a new PDF through the safe output writer (S2). If the
    /// requested filename is occupied, S2 chooses a collision suffix.
    ///
    /// ```compile_fail,E0308
    /// use okilum_pdf::{OutputTarget, PageOpOutput};
    /// use std::path::Path;
    ///
    /// fn replace(output: &PageOpOutput, source: &Path) {
    ///     let _ = output.write(source, &OutputTarget::Replace);
    /// }
    /// ```
    pub fn write(
        &self,
        source_path: &Path,
        filename: &str,
    ) -> Result<PublishedOutput, OutputError> {
        write_output(
            source_path,
            &OutputTarget::NextTo(filename.to_owned()),
            None,
            &self.bytes,
            self.output_check(),
        )
    }
}

/// Two ink counts of the same page agree within 2% (antialiasing slack).
fn ink_matches(want: usize, got: usize) -> bool {
    want.abs_diff(got) <= want.max(got) / 50
}

/// Compare every page of `document` with `expected`, rendering each page to
/// compare its ink.
pub fn verify_pages(document: &PdfDocument, expected: &[ExpectedPage]) -> Result<(), String> {
    check_pages_against(document, None, expected)
}

pub(crate) fn check_pages_against(
    document: &PdfDocument,
    page_ink: Option<&[usize]>,
    expected: &[ExpectedPage],
) -> Result<(), String> {
    if document.sizes().len() != expected.len() {
        return Err(format!(
            "expected {} pages, found {}",
            expected.len(),
            document.sizes().len()
        ));
    }
    for (index, want) in expected.iter().enumerate() {
        let id = document.id();
        let got = with_engine(move |engine| fingerprint(engine, id, index))
            .ok()
            .flatten()
            .ok_or_else(|| format!("page {} cannot be read back", index + 1))?;
        if got.rotation != want.rotation {
            return Err(format!(
                "page {} has /Rotate {}, expected {}",
                index + 1,
                got.rotation,
                want.rotation
            ));
        }
        if got.text != want.text {
            return Err(format!(
                "page {} text differs from its source page",
                index + 1
            ));
        }
        let ink = match page_ink.and_then(|ink| ink.get(index)) {
            Some(&ink) => ink,
            None => with_engine(move |engine| page_ink_of(engine, id, index, 0))
                .ok()
                .flatten()
                .ok_or_else(|| format!("page {} cannot be rendered", index + 1))?,
        };
        if !ink_matches(want.ink, ink) {
            return Err(format!(
                "page {} renders {ink} ink pixels, its source page {}",
                index + 1,
                want.ink
            ));
        }
    }
    Ok(())
}

impl PdfDocument {
    /// Text of page `index` as PDFium extracts it, or `None` when the page
    /// cannot be read or the document forbids copying.
    pub fn page_text(&self, index: usize) -> Option<String> {
        let id = self.id;
        with_engine(move |engine| {
            if engine.allow_copy(id) != Some(true) {
                return None;
            }
            fingerprint(engine, id, index).map(|page| page.text)
        })
        .ok()
        .flatten()
    }

    /// `/Rotate` of page `index` in clockwise degrees (`0`, `90`, `180`, `270`).
    pub fn page_rotation(&self, index: usize) -> Option<u16> {
        let id = self.id;
        with_engine(move |engine| {
            engine
                .page(id, index, |page, api, _| unsafe {
                    rotation_degrees(api.FPDFPage_GetRotation(page))
                })
                .flatten()
        })
        .ok()
        .flatten()
    }
}

/// How to cut a document in [`split`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Split {
    /// One output per zero-based, half-open page range, in the given order.
    Ranges(Vec<Range<usize>>),
    /// Consecutive outputs of `n` pages; the last one may be shorter.
    Every(NonZeroUsize),
}

/// All pages of every source, in order, in one new document.
pub fn merge(
    sources: Vec<Vec<u8>>,
    control: &mut OpControl<'_>,
) -> Result<PageOpOutput, PageOpError> {
    if sources.is_empty() {
        return Err(PageOpError::EmptySelection);
    }
    let sources = sources
        .into_iter()
        .enumerate()
        .map(|(index, bytes)| open_source(index, bytes))
        .collect::<Result<Vec<_>, _>>()?;
    let parts: Vec<(&Source, Vec<usize>)> = sources
        .iter()
        .map(|source| (source, (0..source.page_count()).collect()))
        .collect();
    let total = parts.iter().map(|(_, pages)| pages.len()).sum();
    let mut progress = Counter::new(control, total)?;
    assemble(&parts, &[], &mut progress)
}

/// The listed zero-based pages of `source`, in the listed order, in one new
/// document. A page may be listed once.
pub fn extract(
    source: Vec<u8>,
    pages: &[usize],
    control: &mut OpControl<'_>,
) -> Result<PageOpOutput, PageOpError> {
    let source = open_source(0, source)?;
    let count = source.page_count();
    if pages.is_empty() {
        return Err(PageOpError::EmptySelection);
    }
    check_pages(pages, count)?;
    let mut progress = Counter::new(control, pages.len())?;
    assemble(&[(&source, pages.to_vec())], &[], &mut progress)
}

/// `source` cut into several new documents, one per part of `plan`.
pub fn split(
    source: Vec<u8>,
    plan: &Split,
    control: &mut OpControl<'_>,
) -> Result<Vec<PageOpOutput>, PageOpError> {
    let source = open_source(0, source)?;
    let count = source.page_count();
    let ranges = match plan {
        Split::Ranges(ranges) => ranges.clone(),
        Split::Every(n) => (0..count)
            .step_by(n.get())
            .map(|start| start..(start + n.get()).min(count))
            .collect(),
    };
    if ranges.is_empty() {
        return Err(PageOpError::EmptySelection);
    }
    for range in &ranges {
        if range.start >= range.end {
            return Err(PageOpError::EmptySelection);
        }
        if range.end > count {
            return Err(PageOpError::PageOutOfRange {
                source: 0,
                page: range.end - 1,
                pages: count,
            });
        }
    }
    let total = ranges.iter().map(ExactSizeIterator::len).sum();
    let mut progress = Counter::new(control, total)?;
    ranges
        .into_iter()
        .map(|range| assemble(&[(&source, range.collect())], &[], &mut progress))
        .collect()
}

/// `source` with its pages in `order`: `order[i]` is the zero-based source
/// page shown at position `i`. Every page must appear exactly once.
pub fn reorder(
    source: Vec<u8>,
    order: &[usize],
    control: &mut OpControl<'_>,
) -> Result<PageOpOutput, PageOpError> {
    let source = open_source(0, source)?;
    let count = source.page_count();
    check_pages(order, count)?;
    if order.len() != count {
        return Err(PageOpError::NotAPermutation {
            pages: count,
            given: order.len(),
        });
    }
    let mut progress = Counter::new(control, count)?;
    assemble(&[(&source, order.to_vec())], &[], &mut progress)
}

/// `source` with the listed zero-based pages turned by `rotation`.
pub fn rotate(
    source: Vec<u8>,
    pages: &[usize],
    rotation: Rotation,
    control: &mut OpControl<'_>,
) -> Result<PageOpOutput, PageOpError> {
    let source = open_source(0, source)?;
    if pages.is_empty() {
        return Err(PageOpError::EmptySelection);
    }
    let count = source.page_count();
    check_pages(pages, count)?;
    let mut turns = vec![0; count];
    for &page in pages {
        turns[page] = rotation.quarter_turns();
    }
    let mut progress = Counter::new(control, count)?;
    assemble(&[(&source, (0..count).collect())], &turns, &mut progress)
}

/// `source` without the listed zero-based pages. At least one page must remain.
pub fn delete(
    source: Vec<u8>,
    pages: &[usize],
    control: &mut OpControl<'_>,
) -> Result<PageOpOutput, PageOpError> {
    let source = open_source(0, source)?;
    let count = source.page_count();
    if pages.is_empty() {
        return Err(PageOpError::EmptySelection);
    }
    check_pages(pages, count)?;
    if pages.len() >= count {
        return Err(PageOpError::WouldRemoveAllPages);
    }
    let removed: HashSet<usize> = pages.iter().copied().collect();
    let kept: Vec<usize> = (0..count)
        .filter(|index| !removed.contains(index))
        .collect();
    let mut progress = Counter::new(control, kept.len())?;
    assemble(&[(&source, kept)], &[], &mut progress)
}

/// Progress across the whole operation, which may span several outputs.
struct Counter<'c, 'a> {
    control: &'c mut OpControl<'a>,
    done: usize,
    total: usize,
}

impl<'c, 'a> Counter<'c, 'a> {
    fn new(control: &'c mut OpControl<'a>, total: usize) -> Result<Self, PageOpError> {
        control.check()?;
        control.report(0, total);
        Ok(Self {
            control,
            done: 0,
            total,
        })
    }

    fn check(&self) -> Result<(), PageOpError> {
        self.control.check()
    }

    fn advance(&mut self, pages: usize) {
        self.done += pages;
        self.control.report(self.done, self.total);
    }
}

/// One opened source: the document the operation imports from or edits, a
/// second read-only copy that is only rendered (rendering can add generated
/// appearance streams to annotation dictionaries, which must not reach the
/// output), and the bytes both were opened from.
struct Source {
    document: PdfDocument,
    probe: PdfDocument,
    /// What the new catalog drops from this source; `internal_links` is 0.
    structure: Dropped,
    /// The source names `/OCProperties` (and lopdf found it in the catalog).
    layered: bool,
    /// The source names each of [`COPIED_KEYS`] somewhere.
    copied_names: [bool; 3],
    bytes: Vec<u8>,
    /// The source as lopdf reads it, parsed on first use.
    parsed: OnceCell<Option<lopdf::Document>>,
}

impl Source {
    fn page_count(&self) -> usize {
        self.document.sizes().len()
    }

    /// The source parsed by lopdf, `None` if lopdf cannot read it.
    fn lopdf(&self) -> Option<&lopdf::Document> {
        self.parsed
            .get_or_init(|| lopdf::Document::load_mem(&self.bytes).ok())
            .as_ref()
    }
}

fn open_document(index: usize, bytes: Vec<u8>) -> Result<PdfDocument, PageOpError> {
    let document = PdfDocument::open(bytes, None).map_err(|error| match error {
        OpenError::NeedsPassword => PageOpError::Encrypted { source: index },
        error => PageOpError::Open {
            source: index,
            error,
        },
    })?;
    if document.encryption().is_some() {
        return Err(PageOpError::Encrypted { source: index });
    }
    Ok(document)
}

fn open_source(index: usize, bytes: Vec<u8>) -> Result<Source, PageOpError> {
    let probe = open_document(index, bytes.clone())?;
    let signatures = !matches!(
        signature_status(&bytes, None),
        Ok(SignatureStatus::Unsigned)
    );
    let document = open_document(index, bytes.clone())?;
    let probe_id = probe.id();
    let (mut structure, names) = with_engine(move |engine| {
        let api = engine.bindings();
        let handle = engine.document_handle(probe_id)?;
        // Serialize the probe copy (never imported from) and read its names.
        // A non-incremental PDFium save writes every object uncompressed,
        // outside object streams, with name escapes decoded, so the catalog
        // is plain text there even when the source packs it.
        let mut names = NameScan::default();
        if !save_with(api, handle, FPDF_NO_INCREMENTAL, &mut |data| {
            names.feed(data)
        }) {
            return None;
        }
        names.finish();
        let meta = |tag: &str| unsafe { api.FPDF_GetMetaText(handle, tag, null_mut(), 0) > 2 };
        let structure = unsafe {
            Dropped {
                outlines: !api.FPDFBookmark_GetFirstChild(handle, null_mut()).is_null(),
                form: api.FPDF_GetFormType(handle) != 0,
                attachments: api.FPDFDoc_GetAttachmentCount(handle) > 0,
                signatures,
                tagged: api.FPDFCatalog_IsTagged(handle) != 0,
                page_labels: api.FPDF_GetPageLabel(handle, 0, null_mut(), 0) > 0,
                metadata: ["Title", "Author", "Subject", "Keywords"]
                    .into_iter()
                    .any(meta),
                ..Dropped::default()
            }
        };
        Some((structure, names.found))
    })
    .ok()
    .flatten()
    .ok_or(PageOpError::Engine)?;
    let source = Source {
        document,
        probe,
        structure,
        layered: names[NameScan::OC_PROPERTIES],
        copied_names: [names[1], names[2], names[3]],
        bytes,
        parsed: OnceCell::new(),
    };
    if source.layered {
        // The catalog writer copies the layers from lopdf's reading. A name
        // lopdf cannot find in the catalog (unreadable file, or a stray name
        // elsewhere) refuses the source as before: a false positive refuses
        // a file, a false negative would change what it shows.
        let in_catalog = source
            .lopdf()
            .and_then(|document| document.catalog().ok())
            .is_some_and(|catalog| {
                catalog
                    .iter()
                    .any(|(key, _)| crate::signatures::decoded(key).as_slice() == b"OCProperties")
            });
        if !in_catalog {
            return Err(PageOpError::OptionalContent { source: index });
        }
    }
    if names[NameScan::METADATA] {
        // `/Metadata` also names image and page metadata streams; only the
        // catalog entry is document XMP. Unreadable counts as present.
        structure.xmp_metadata = source.lopdf().is_none_or(|document| {
            document.catalog().is_ok_and(|catalog| {
                catalog
                    .iter()
                    .any(|(key, _)| crate::signatures::decoded(key).as_slice() == b"Metadata")
            })
        });
    }
    Ok(Source {
        structure,
        ..source
    })
}

/// Which of [`NameScan::NAMES`] a serialized document names anywhere.
///
/// `/OCProperties` marks a layered source: any optional content needs the
/// catalog writer, not only an OFF state, because membership dictionaries
/// (`/OCMD` with `/P /AllOff`, `/VE [/Not …]`) hide content with every group
/// ON and PDFium's page import can lose the page `/Properties` mapping that
/// ties marked content to them (r5 review of #3406). The other names gate
/// reading the source with lopdf for catalog entries.
#[derive(Default)]
struct NameScan {
    /// Length and first bytes of the name being read, after its `/`.
    name: Option<(usize, [u8; Self::LONGEST])>,
    found: [bool; 5],
}

impl NameScan {
    const LONGEST: usize = b"ViewerPreferences".len();
    /// `OCProperties`, then [`COPIED_KEYS`], then `Metadata`.
    const NAMES: [&'static [u8]; 5] = [
        b"OCProperties",
        COPIED_KEYS[0],
        COPIED_KEYS[1],
        COPIED_KEYS[2],
        b"Metadata",
    ];
    const OC_PROPERTIES: usize = 0;
    const METADATA: usize = 4;

    fn feed(&mut self, data: &[u8]) {
        for &byte in data {
            let delimiter = matches!(
                byte,
                b'\0'
                    | b'\t'
                    | b'\n'
                    | 0x0c
                    | b'\r'
                    | b' '
                    | b'('
                    | b')'
                    | b'<'
                    | b'>'
                    | b'['
                    | b']'
                    | b'{'
                    | b'}'
                    | b'/'
                    | b'%'
            );
            if !delimiter {
                if let Some((len, bytes)) = self.name.as_mut() {
                    if let Some(slot) = bytes.get_mut(*len) {
                        *slot = byte;
                    }
                    *len += 1;
                }
                continue;
            }
            self.finish();
            if byte == b'/' {
                self.name = Some((0, [0; Self::LONGEST]));
            }
        }
    }

    /// End the name being read, if any (a delimiter or the end of the file).
    fn finish(&mut self) {
        if let Some((len, bytes)) = self.name.take() {
            if let Some(name) = bytes.get(..len) {
                for (found, wanted) in self.found.iter_mut().zip(Self::NAMES) {
                    *found |= name == wanted;
                }
            }
        }
    }
}

fn check_pages(pages: &[usize], count: usize) -> Result<(), PageOpError> {
    let mut seen = HashSet::with_capacity(pages.len());
    for &page in pages {
        if page >= count {
            return Err(PageOpError::PageOutOfRange {
                source: 0,
                page,
                pages: count,
            });
        }
        if !seen.insert(page) {
            return Err(PageOpError::DuplicatePage { page });
        }
    }
    Ok(())
}

/// Expected output page for source page `index` turned by `turns` quarter
/// turns, plus what each of its annotations is as a link. Unrotated text and
/// links come from the working document; ink and rotated text come from the probe copy.
fn expected_page(
    engine: &Engine,
    source: (u64, u64),
    index: usize,
    turns: u16,
) -> Option<(ExpectedPage, Vec<LinkDestination>)> {
    let (id, probe) = source;
    let page = fingerprint(engine, id, index)?;
    let rotation = (page.rotation / 90 + turns) % 4 * 90;
    let ink = page_ink_of(engine, probe, index, turns)?;
    let text = if rotation != page.rotation {
        rotated_text(engine, probe, index, page.rotation, rotation)?
    } else {
        page.text
    };
    let links = page_links(engine, id, index)?;
    Some((
        ExpectedPage {
            text,
            rotation,
            ink,
        },
        links,
    ))
}

/// Internal link targets among `links` (unresolved ones as `None`).
fn internal_targets(links: &[LinkDestination]) -> impl Iterator<Item = Option<usize>> + '_ {
    links.iter().filter_map(|link| match link {
        LinkDestination::Internal(target) => Some(*target),
        _ => None,
    })
}

/// Text of `probe` page `index` as PDFium extracts it at `/Rotate = to`,
/// restoring `from` on `probe` afterwards.
///
/// `FPDFText_LoadPage` orders multi-line text according to the page's
/// `/Rotate`, so comparing a rotated output against unrotated source text
/// fails even when the page content is untouched. Reading from the probe copy
/// after setting `/Rotate` and reloading the page keeps the post-publish text
/// check exact without mutating the source document imported from.
fn rotated_text(engine: &Engine, probe: u64, index: usize, from: u16, to: u16) -> Option<String> {
    engine.page(probe, index, |page, api, _| unsafe {
        api.FPDFPage_SetRotation(page, c_int::from(to / 90));
    })?;
    let text = engine
        .text(probe, index, |_, text, api, _| page_text(api, text))
        .flatten();
    engine.page(probe, index, |page, api, _| unsafe {
        api.FPDFPage_SetRotation(page, c_int::from(from / 90));
    });
    text
}

/// Import `parts` into a new document, [`IMPORT_CHUNK_PAGES`] per engine job.
///
/// `FPDF_ImportPagesByIndex` maps source pages to new pages as it goes, and
/// the mapping starts over on every call: a link whose target page was not
/// yet imported in the same call loses its destination. Within each chunk,
/// link targets are therefore imported before the pages that link to them,
/// and the chunk is then moved into its intended order. A link that still
/// lost its target (across chunks, or in a cycle) is tagged and relinked by
/// the catalog writer, which writes the source destination with the output
/// page. Links to pages outside the output are removed and counted in
/// [`Dropped::internal_links`].
fn assemble(
    parts: &[(&Source, Vec<usize>)],
    turns: &[u16],
    progress: &mut Counter<'_, '_>,
) -> Result<PageOpOutput, PageOpError> {
    if parts.iter().all(|(_, pages)| pages.is_empty()) {
        return Err(PageOpError::EmptySelection);
    }
    let target = PdfDocument::create_empty().ok_or(PageOpError::Engine)?;
    let target_id = target.id();
    let mut pages = Vec::new();
    let mut page_sources = Vec::new();
    let mut relinks: Vec<Relink> = Vec::new();
    let mut dropped = Dropped::default();
    let mut source_links = 0;
    let mut output_links = 0;
    // Links tagged for the catalog writer to relink.
    let mut tagged_links = 0;
    // Links whose target page is part of the output (same source part).
    let mut remappable_links = 0;
    let mut offset = 0;
    for (part, (source, indices)) in parts.iter().enumerate() {
        // Source page → its output page.
        let output_of: Arc<HashMap<usize, usize>> = Arc::new(
            indices
                .iter()
                .enumerate()
                .map(|(position, &page)| (page, offset + position))
                .collect(),
        );
        offset += indices.len();
        let source_id = source.document.id();
        let probe_id = source.probe.id();
        let structure = source.structure;
        dropped.outlines |= structure.outlines;
        dropped.form |= structure.form;
        dropped.attachments |= structure.attachments;
        dropped.signatures |= structure.signatures;
        dropped.tagged |= structure.tagged;
        dropped.page_labels |= structure.page_labels;
        dropped.metadata |= structure.metadata;
        dropped.xmp_metadata |= structure.xmp_metadata;
        page_sources.extend(indices.iter().map(|&page| (part, page)));
        for chunk in indices.chunks(IMPORT_CHUNK_PAGES) {
            progress.check()?;
            let chunk = chunk.to_vec();
            let turns: Vec<u16> = chunk
                .iter()
                .map(|&page| turns.get(page).copied().unwrap_or(0))
                .collect();
            let chunk_output_of = Arc::clone(&output_of);
            let first_relink = relinks.len();
            let imported = with_engine(move |engine| {
                let expected = chunk
                    .iter()
                    .zip(turns)
                    .map(|(&page, turns)| expected_page(engine, (source_id, probe_id), page, turns))
                    .collect::<Option<Vec<_>>>()?;
                let targets: Vec<Vec<_>> = expected
                    .iter()
                    .map(|(_, links)| {
                        internal_targets(links)
                            .flatten()
                            .filter_map(|target| chunk.iter().position(|&page| page == target))
                            .collect()
                    })
                    .collect();
                let order = links_first(&targets);
                let api = engine.bindings();
                let from = engine.document_handle(source_id)?;
                let into = engine.document_handle(target_id)?;
                let at = unsafe { api.FPDF_GetPageCount(into) };
                let import: Vec<c_int> = order.iter().map(|&k| chunk[k] as c_int).collect();
                unsafe {
                    if api.FPDF_ImportPagesByIndex(
                        into,
                        from,
                        import.as_ptr(),
                        import.len() as c_ulong,
                        at,
                    ) == 0
                        || api.FPDF_GetPageCount(into) != at + import.len() as c_int
                    {
                        return None;
                    }
                }
                if order.iter().enumerate().any(|(slot, &k)| slot != k) {
                    // Page `k` of the chunk sits at `at + slot` where order[slot] == k.
                    let mut slot_of = vec![0; order.len()];
                    for (slot, &k) in order.iter().enumerate() {
                        slot_of[k] = slot;
                    }
                    let moves: Vec<c_int> =
                        slot_of.iter().map(|&slot| at + slot as c_int).collect();
                    // The new document's page tree is flat and imported pages
                    // carry their inherited attributes, so moving is lossless.
                    if unsafe {
                        api.FPDF_MovePages(into, moves.as_ptr(), moves.len() as c_ulong, at)
                    } == 0
                    {
                        return None;
                    }
                }
                let mut fixed = LinkFix {
                    next_relink: first_relink,
                    ..LinkFix::default()
                };
                for (position, (want, links)) in expected.iter().enumerate() {
                    let index = at as usize + position;
                    engine.page(target_id, index, |page, api, _| unsafe {
                        let rotation = c_int::from(want.rotation / 90);
                        if api.FPDFPage_GetRotation(page) != rotation {
                            api.FPDFPage_SetRotation(page, rotation);
                        }
                    })?;
                    fix_links(
                        engine,
                        target_id,
                        index,
                        chunk[position],
                        links,
                        &chunk_output_of,
                        &mut fixed,
                    )?;
                }
                Some((expected, fixed))
            })
            .ok()
            .flatten()
            .ok_or(PageOpError::Engine)?;
            let (expected, fixed) = imported;
            progress.advance(expected.len());
            source_links += expected
                .iter()
                .map(|(_, links)| internal_targets(links).count())
                .sum::<usize>();
            remappable_links += expected
                .iter()
                .flat_map(|(_, links)| internal_targets(links).flatten())
                .filter(|target| output_of.contains_key(target))
                .count();
            output_links += fixed.kept;
            tagged_links += fixed.relinks.len();
            dropped.inert_links += fixed.inert_removed;
            relinks.extend(fixed.relinks.into_iter().map(|mut relink| {
                relink.part = part;
                relink
            }));
            pages.extend(expected.into_iter().map(|(page, _)| page));
        }
    }
    progress.check()?;
    let bytes = with_engine(move |engine| {
        let handle = engine.document_handle(target_id)?;
        save_as_copy(engine.bindings(), handle, FPDF_NO_INCREMENTAL)
    })
    .ok()
    .flatten()
    .ok_or(PageOpError::Engine)?;
    // A cancel raised during serialization still produces nothing.
    progress.check()?;

    // Internal links PDFium's import remapped by itself.
    let pdfium_kept = output_links - tagged_links;
    // The catalog writer reads a source with lopdf only when it needs it.
    let plan = CatalogPlan {
        parts: parts
            .iter()
            .enumerate()
            .map(|(part, (source, _))| {
                let wanted = source.layered
                    || source.copied_names.iter().any(|&seen| seen)
                    || relinks.iter().any(|relink| relink.part == part);
                PartSource {
                    document: if wanted { source.lopdf() } else { None },
                    layered: source.layered,
                }
            })
            .collect(),
        pages: page_sources,
        relinks,
    };
    let bytes = if plan.needed() {
        let (bytes, unkept) = catalog::finish(bytes, &plan).map_err(|error| match error {
            CatalogError::Layers(part) => PageOpError::OptionalContent { source: part },
            CatalogError::Output => PageOpError::Engine,
        })?;
        output_links -= unkept.relinks;
        dropped.lang |= unkept.keys[0];
        dropped.viewer_preferences |= unkept.keys[1];
        dropped.output_intents |= unkept.keys[2];
        bytes
    } else {
        bytes
    };
    // Names seen in a source lopdf cannot read: report them as dropped.
    for ((source, _), part) in parts.iter().zip(&plan.parts) {
        if part.document.is_none() {
            dropped.lang |= source.copied_names[0];
            dropped.viewer_preferences |= source.copied_names[1];
            dropped.output_intents |= source.copied_names[2];
        }
    }
    dropped.internal_links = source_links.saturating_sub(output_links);
    dropped.unmapped_links = remappable_links.saturating_sub(pdfium_kept);
    progress.check()?;
    Ok(PageOpOutput {
        bytes,
        pages,
        dropped,
    })
}

/// An import order for `chunk` (positions into it) in which every page comes
/// after the pages of the chunk it links to, where the links allow it.
fn links_first(targets: &[Vec<usize>]) -> Vec<usize> {
    let mut order = Vec::with_capacity(targets.len());
    let mut visited = vec![false; targets.len()];
    for start in 0..targets.len() {
        // Iterative post-order DFS: a page is emitted after its link targets.
        let mut stack = vec![(start, 0)];
        if visited[start] {
            continue;
        }
        visited[start] = true;
        while let Some((node, next)) = stack.pop() {
            if let Some(&target) = targets[node].get(next) {
                stack.push((node, next + 1));
                if !visited[target] {
                    visited[target] = true;
                    stack.push((target, 0));
                }
            } else {
                order.push(node);
            }
        }
    }
    order
}

/// A BGRA render of page `index`, `width` pixels wide, with `turns` extra
/// clockwise quarter turns and annotations drawn (as `PdfDocument::render`).
fn render_page(engine: &Engine, id: u64, index: usize, turns: u16, width: u32) -> Option<Vec<u8>> {
    render_page_sized(engine, id, index, turns, width).map(|(_, _, bgra)| bgra)
}

/// [`render_page`] with the bitmap width and height.
pub(crate) fn render_page_sized(
    engine: &Engine,
    id: u64,
    index: usize,
    turns: u16,
    width: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    engine
        .page(id, index, |page, api, _| unsafe {
            let (w, h) = (api.FPDF_GetPageWidthF(page), api.FPDF_GetPageHeightF(page));
            let size = if turns % 2 == 1 {
                PageSize {
                    width: h,
                    height: w,
                }
            } else {
                PageSize {
                    width: w,
                    height: h,
                }
            };
            let (w, h) = bitmap_size(size, width);
            let mut bgra = vec![255u8; (w * h * 4) as usize];
            let bitmap = api.FPDFBitmap_CreateEx(
                w as c_int,
                h as c_int,
                4,
                bgra.as_mut_ptr().cast(),
                w as c_int * 4,
            );
            if bitmap.is_null() {
                return None;
            }
            // FPDF_ANNOT = 1, as in `PdfDocument::render`.
            api.FPDF_RenderPageBitmap(
                bitmap,
                page,
                0,
                0,
                w as c_int,
                h as c_int,
                c_int::from(turns % 4),
                1,
            );
            api.FPDFBitmap_Destroy(bitmap);
            Some((w, h, bgra))
        })
        .flatten()
}

/// Ink of page `index` rendered at the verification width with `turns`
/// extra clockwise quarter turns, exactly as [`crate::write_output`] counts
/// it for a page whose `/Rotate` includes those turns.
fn page_ink_of(engine: &Engine, id: u64, index: usize, turns: u16) -> Option<usize> {
    render_page(engine, id, index, turns, VERIFY_RENDER_WIDTH).map(|bgra| ink_pixels(&bgra))
}

/// What each annotation of page `index` is as a link, by annotation index.
fn page_links(engine: &Engine, id: u64, index: usize) -> Option<Vec<LinkDestination>> {
    let document = engine.document_handle(id)?;
    engine.page(id, index, |page, api, _| {
        (0..unsafe { api.FPDFPage_GetAnnotCount(page) })
            .map(|index| unsafe {
                let annotation = api.FPDFPage_GetAnnot(page, index);
                if annotation.is_null() {
                    return LinkDestination::Other;
                }
                let link = link_destination(api, document, annotation);
                api.FPDFPage_CloseAnnot(annotation);
                link
            })
            .collect()
    })
}

/// Link bookkeeping for one chunk of imported pages.
#[derive(Default)]
struct LinkFix {
    /// Internal links kept (remapped by PDFium, or tagged for relinking).
    kept: usize,
    /// Inert links removed because they could not be matched.
    inert_removed: usize,
    /// Links tagged for the catalog writer (`part` is filled in later).
    relinks: Vec<Relink>,
    /// Index of the next relink in the whole output.
    next_relink: usize,
}

/// Settle the links of imported page `index` (source page `source_page`,
/// whose annotations are `source`).
///
/// When the imported page has as many annotations as its source page (the
/// import copies `/Annots` in order), each annotation is matched by index:
/// an internal link to a page in the output stays if PDFium remapped it to
/// that page and is tagged for relinking otherwise; one to a page outside
/// the output, or to nowhere, is removed; an inert link (no action, no
/// destination) stays. Without that match, internal links PDFium did not
/// remap to a page their source links lead to are removed, and inert links
/// are removed and counted.
fn fix_links(
    engine: &Engine,
    id: u64,
    index: usize,
    source_page: usize,
    source: &[LinkDestination],
    output_of: &HashMap<usize, usize>,
    fixed: &mut LinkFix,
) -> Option<()> {
    let document = engine.document_handle(id)?;
    let wanted: Vec<usize> = internal_targets(source)
        .flatten()
        .filter_map(|target| output_of.get(&target).copied())
        .collect();
    engine.page(id, index, |page, api, _| {
        let count = unsafe { api.FPDFPage_GetAnnotCount(page) };
        let matched = usize::try_from(count).ok() == Some(source.len());
        for annot in (0..count).rev() {
            let annotation = unsafe { api.FPDFPage_GetAnnot(page, annot) };
            if annotation.is_null() {
                continue;
            }
            let link = link_destination(api, document, annotation);
            let keep = if matched {
                match (&source[annot as usize], &link) {
                    (LinkDestination::Internal(Some(target)), _) => {
                        match output_of.get(target) {
                            Some(&to) if matches!(link, LinkDestination::Internal(Some(t)) if t == to) => true,
                            Some(&to) => {
                                let tag = fixed.next_relink.to_string();
                                let tagged = unsafe {
                                    api.FPDFAnnot_SetStringValue_str(annotation, RELINK_KEY, &tag)
                                } != 0;
                                if tagged {
                                    fixed.relinks.push(Relink {
                                        part: 0,
                                        page: index,
                                        source_page,
                                        source_annot: annot as usize,
                                        source_target: *target,
                                        target: to,
                                    });
                                    fixed.next_relink += 1;
                                }
                                tagged
                            }
                            None => false,
                        }
                    }
                    (LinkDestination::Internal(None), _) => false,
                    _ => true,
                }
            } else {
                match link {
                    LinkDestination::Internal(Some(target)) => wanted.contains(&target),
                    LinkDestination::Internal(None) | LinkDestination::Inert => false,
                    LinkDestination::Other => true,
                }
            };
            unsafe { api.FPDFPage_CloseAnnot(annotation) };
            if keep {
                if matched {
                    fixed.kept += usize::from(matches!(
                        source[annot as usize],
                        LinkDestination::Internal(Some(_))
                    ));
                } else {
                    fixed.kept += usize::from(matches!(link, LinkDestination::Internal(_)));
                }
            } else {
                (unsafe { api.FPDFPage_RemoveAnnot(page, annot) } != 0).then_some(())?;
            }
        }
        if !matched {
            fixed.inert_removed += source
                .iter()
                .filter(|link| matches!(link, LinkDestination::Inert))
                .count();
        }
        Some(())
    })?
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkDestination {
    Other,
    Inert,
    Internal(Option<usize>),
}

/// Distinguish a local page destination from other actions, such as URLs.
/// An imported Link can also be left with no action or destination at all.
fn link_destination(
    api: &dyn PdfiumLibraryBindings,
    document: FPDF_DOCUMENT,
    annotation: FPDF_ANNOTATION,
) -> LinkDestination {
    unsafe {
        let link = api.FPDFAnnot_GetLink(annotation);
        if link.is_null() {
            return LinkDestination::Other;
        }
        let action = api.FPDFLink_GetAction(link);
        let has_dest = api.FPDFAnnot_HasKey(annotation, "Dest") != 0;
        let goto = !action.is_null() && api.FPDFAction_GetType(action) == PDFACTION_GOTO;
        if !has_dest && !goto {
            return if action.is_null() {
                LinkDestination::Inert
            } else {
                LinkDestination::Other
            };
        }
        let dest = if has_dest {
            api.FPDFLink_GetDest(document, link)
        } else {
            api.FPDFAction_GetDest(document, action)
        };
        let target = (!dest.is_null())
            .then(|| api.FPDFDest_GetDestPageIndex(document, dest))
            .filter(|&target| (0..api.FPDF_GetPageCount(document)).contains(&target))
            .map(|target| target as usize);
        LinkDestination::Internal(target)
    }
}

fn rotation_degrees(raw: c_int) -> Option<u16> {
    (0..4).contains(&raw).then(|| raw as u16 * 90)
}

/// Text and `/Rotate` of one page.
struct Fingerprint {
    text: String,
    rotation: u16,
}

/// Text and `/Rotate` of one page, read on the engine thread.
fn fingerprint(engine: &Engine, id: u64, index: usize) -> Option<Fingerprint> {
    engine.text(id, index, |page, text, api, _| {
        let rotation = rotation_degrees(unsafe { api.FPDFPage_GetRotation(page) })?;
        Some(Fingerprint {
            text: page_text(api, text)?,
            rotation,
        })
    })?
}

fn page_text(api: &dyn PdfiumLibraryBindings, text: FPDF_TEXTPAGE) -> Option<String> {
    let count = unsafe { api.FPDFText_CountChars(text) };
    if count < 0 {
        return None;
    }
    if count == 0 {
        return Some(String::new());
    }
    // `FPDFText_GetText` writes UTF-16 plus a terminator and returns that length.
    let mut buffer = vec![0u16; count as usize + 1];
    let written = unsafe { api.FPDFText_GetText(text, 0, count, buffer.as_mut_ptr()) };
    if written <= 0 {
        return None;
    }
    buffer.truncate((written as usize - 1).min(count as usize));
    Some(String::from_utf16_lossy(&buffer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_fix_counts_inert_link_already_missing_from_import() {
        let bytes = crate::fixture::pdf(&[(300., 200., [0.4, 0.8, 0.9])]);
        let imported = PdfDocument::open(bytes, None).unwrap();
        let id = imported.id();
        let mut fixed = LinkFix::default();
        with_engine(|engine| {
            assert_eq!(page_links(engine, id, 0).unwrap(), []);
            fix_links(
                engine,
                id,
                0,
                0,
                &[LinkDestination::Inert],
                &HashMap::new(),
                &mut fixed,
            )
            .unwrap();
        })
        .unwrap();
        assert_eq!(fixed.inert_removed, 1);
    }
}
