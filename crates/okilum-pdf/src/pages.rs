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
//! Two families, with different structure kept (see `docs/pdf-tool.md`):
//!
//! - **Assembled** outputs ([`merge`], [`extract`], [`split`]) import pages
//!   into a new document with `FPDF_ImportPagesByIndex`. Page content,
//!   annotations and links come along. The catalog does not: outlines and the
//!   `/AcroForm` are dropped (S1 spike 1), and imported form widgets keep only
//!   their appearance. [`PageOpOutput::dropped`] says what a source lost.
//! - **In-place** edits ([`reorder`], [`rotate`], [`delete`]) change the
//!   source document and save it in full, so its catalog (outlines, forms,
//!   metadata) is kept. A [`reorder`] whose pages would lose inherited
//!   resources falls back to the assembled path (see [`reorder`]).
//!
//! Every expected page also carries its ink count, rendered from a separate,
//! read-only copy of its source, so a page that turns blank or changes its
//! look fails verification. Digitally signed sources are reported in
//! [`Dropped::signatures`], and [`PageOpOutput::write`] refuses to replace a
//! signed original. A replacement is bound to the exact source bytes the
//! operation read: a source that changed since is a revision conflict.
//!
//! Encrypted sources, including owner-password-only files that open without
//! a password, are refused with [`PageOpError::Encrypted`]: a new document
//! would silently drop their protection. Saving an unlocked copy first is a
//! separate, explicit step (S4).
//!
//! Long operations report [`Progress`] and check a cancel flag between
//! engine jobs of at most [`IMPORT_CHUNK_PAGES`] pages, so viewer renders can
//! interleave on the single PDFium thread.

use crate::doc::{OpenError, PdfDocument};
use crate::engine::{with_engine, Engine};
use crate::output::{
    ink_pixels, write_output, OutputCheck, OutputError, OutputTarget, PublishedOutput,
    VERIFY_RENDER_WIDTH,
};
use crate::render::{bitmap_size, PageSize};
use crate::save::{save_as_copy, FPDF_NO_INCREMENTAL};
use pdfium_render::prelude::{PdfiumLibraryBindings, FPDF_LINK, FPDF_TEXTPAGE, FS_RECTF};
use std::collections::HashSet;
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

    fn check(&self) -> Result<(), PageOpError> {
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
    /// Output page `page` (zero-based) would not look like its source page,
    /// for example because it lost inherited resources.
    ContentChanged {
        page: usize,
    },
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
            Self::ContentChanged { page } => write!(
                f,
                "page {} would not look like its source page; nothing was produced",
                page + 1
            ),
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
    /// A source was digitally signed. Its signatures do not survive: an
    /// assembled output drops them with the form, and an in-place edit is a
    /// full rewrite that invalidates them. [`PageOpOutput::write`] refuses
    /// [`OutputTarget::Replace`] for such an output.
    pub signatures: bool,
    /// Links to a page of the same document that lead nowhere in the output:
    /// their target page is not in it, or PDFium's import could not remap
    /// them (see `docs/pdf-tool.md`).
    pub internal_links: usize,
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
    /// The bytes of the (first) source this output was made from. A
    /// [`OutputTarget::Replace`] succeeds only while the file still holds them.
    pub(crate) source: Arc<[u8]>,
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

    /// Publish through the safe output writer (S2) with [`Self::output_check`].
    ///
    /// [`OutputTarget::Replace`] is bound to the source bytes this output was
    /// made from: if `source_path` holds anything else (a newer revision, or
    /// another file), the result is [`OutputError::RevisionConflict`] and
    /// nothing is written. A signed source is never replaced
    /// ([`OutputError::SignedSource`]); a new file is still allowed.
    pub fn write(
        &self,
        source_path: &Path,
        target: &OutputTarget,
    ) -> Result<PublishedOutput, OutputError> {
        if matches!(target, OutputTarget::Replace) && self.dropped.signatures {
            return Err(OutputError::SignedSource);
        }
        write_output(
            source_path,
            target,
            Some(&self.source),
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

fn check_pages_against(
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

/// All pages of every source, in order, in one new document. A
/// [`OutputTarget::Replace`] of the result replaces the first source.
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
    assemble(&parts, &mut progress)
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
    assemble(&[(&source, pages.to_vec())], &mut progress)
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
        .map(|range| assemble(&[(&source, range.collect())], &mut progress))
        .collect()
}

/// `source` with its pages in `order`: `order[i]` is the zero-based source
/// page shown at position `i`. Every page must appear exactly once.
///
/// The pages are moved in place, so the catalog is kept. Before the move,
/// every page gets its effective `/Rotate`, `/MediaBox` and `/CropBox` as
/// its own entries, because `FPDF_MovePages` re-parents pages and an
/// inherited value would be lost or replaced. PDFium cannot copy an
/// inherited `/Resources` dictionary the same way; when the moved pages no
/// longer render like their sources, the reorder is rebuilt as an assembled
/// output instead (import resolves every inherited attribute), and
/// [`PageOpOutput::dropped`] reports the structure that path does not keep.
/// Progress then restarts for the second pass.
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
    let id = source.document.id();
    let moves: Vec<c_int> = order.iter().map(|&page| page as c_int).collect();
    let in_place = edit_in_place(
        &source,
        control,
        order.to_vec(),
        vec![0; count],
        move |engine| {
            if !(0..count).all(|index| materialize_inherited(engine, id, index)) {
                return false;
            }
            engine.document_handle(id).is_some_and(|handle| unsafe {
                // Moving every page, in the new order, to index 0 yields exactly that order.
                engine
                    .bindings()
                    .FPDF_MovePages(handle, moves.as_ptr(), moves.len() as c_ulong, 0)
                    != 0
            })
        },
    );
    match in_place {
        Err(PageOpError::ContentChanged { .. }) => {
            let fresh = open_source(0, source.bytes.to_vec())?;
            let mut progress = Counter::new(control, count)?;
            assemble(&[(&fresh, order.to_vec())], &mut progress)
        }
        result => result,
    }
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
    let id = source.document.id();
    let mut turns = vec![0; count];
    for &page in pages {
        turns[page] = rotation.quarter_turns();
    }
    let edit_pages = pages.to_vec();
    edit_in_place(
        &source,
        control,
        (0..count).collect(),
        turns,
        move |engine| {
            edit_pages.iter().all(|&index| {
                engine
                    .page(id, index, |page, api, _| unsafe {
                        let Some(current) = rotation_degrees(api.FPDFPage_GetRotation(page)) else {
                            return false;
                        };
                        let turned = rotation.apply(current);
                        api.FPDFPage_SetRotation(page, c_int::from(turned / 90));
                        rotation_degrees(api.FPDFPage_GetRotation(page)) == Some(turned)
                    })
                    .unwrap_or(false)
            })
        },
    )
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
    let mut descending = pages.to_vec();
    descending.sort_unstable_by(|a, b| b.cmp(a));
    let id = source.document.id();
    edit_in_place(&source, control, kept, vec![0; count], move |engine| {
        let api = engine.bindings();
        engine.document_handle(id).is_some_and(|handle| unsafe {
            let before = api.FPDF_GetPageCount(handle);
            for &page in &descending {
                api.FPDFPage_Delete(handle, page as c_int);
            }
            api.FPDF_GetPageCount(handle) == before - descending.len() as c_int
        })
    })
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
    bytes: Arc<[u8]>,
    signed: bool,
}

impl Source {
    fn page_count(&self) -> usize {
        self.document.sizes().len()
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
    let shared: Arc<[u8]> = Arc::from(bytes.as_slice());
    let document = open_document(index, bytes)?;
    let probe = open_document(index, shared.to_vec())?;
    let id = document.id();
    let signed = with_engine(move |engine| {
        let handle = engine.document_handle(id)?;
        Some(unsafe { engine.bindings().FPDF_GetSignatureCount(handle) } > 0)
    })
    .ok()
    .flatten()
    .ok_or(PageOpError::Engine)?;
    Ok(Source {
        document,
        probe,
        bytes: shared,
        signed,
    })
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
/// turns, plus the number of its internal links. Text and links come from
/// the working document, ink from the probe copy.
fn expected_page(
    engine: &Engine,
    source: (u64, u64),
    index: usize,
    turns: u16,
) -> Option<(ExpectedPage, usize)> {
    let (id, probe) = source;
    let page = fingerprint(engine, id, index)?;
    let ink = page_ink_of(engine, probe, index, turns)?;
    let links = internal_link_targets(engine, id, index)?.len();
    Some((
        ExpectedPage {
            text: page.text,
            rotation: (page.rotation / 90 + turns) % 4 * 90,
            ink,
        },
        links,
    ))
}

/// Import `parts` into a new document, [`IMPORT_CHUNK_PAGES`] per engine job.
///
/// `FPDF_ImportPagesByIndex` maps source pages to new pages as it goes, and
/// the mapping starts over on every call: a link whose target page was not
/// yet imported in the same call loses its destination. Within each chunk,
/// link targets are therefore imported before the pages that link to them,
/// and the chunk is then moved into its intended order. Links across chunks
/// or in a cycle can still be lost; [`Dropped::internal_links`] counts them.
fn assemble(
    parts: &[(&Source, Vec<usize>)],
    progress: &mut Counter<'_, '_>,
) -> Result<PageOpOutput, PageOpError> {
    if parts.iter().all(|(_, pages)| pages.is_empty()) {
        return Err(PageOpError::EmptySelection);
    }
    let target = PdfDocument::create_empty().ok_or(PageOpError::Engine)?;
    let target_id = target.id();
    let mut pages = Vec::new();
    let mut dropped = Dropped::default();
    let mut source_links = 0;
    let mut output_links = 0;
    for (source, indices) in parts {
        let source_id = source.document.id();
        let probe_id = source.probe.id();
        let structure = with_engine(move |engine| {
            let api = engine.bindings();
            let handle = engine.document_handle(source_id)?;
            Some(unsafe {
                Dropped {
                    outlines: !api.FPDFBookmark_GetFirstChild(handle, null_mut()).is_null(),
                    form: api.FPDF_GetFormType(handle) != 0,
                    ..Dropped::default()
                }
            })
        })
        .ok()
        .flatten()
        .ok_or(PageOpError::Engine)?;
        dropped.outlines |= structure.outlines;
        dropped.form |= structure.form;
        dropped.signatures |= source.signed;
        for chunk in indices.chunks(IMPORT_CHUNK_PAGES) {
            progress.check()?;
            let chunk = chunk.to_vec();
            let imported = with_engine(move |engine| {
                let expected = chunk
                    .iter()
                    .map(|&page| expected_page(engine, (source_id, probe_id), page, 0))
                    .collect::<Option<Vec<_>>>()?;
                let order = links_first(engine, source_id, &chunk)?;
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
                let kept = (0..chunk.len())
                    .map(|offset| {
                        internal_link_targets(engine, target_id, at as usize + offset)
                            .map(|links| links.len())
                    })
                    .sum::<Option<usize>>()?;
                Some((expected, kept))
            })
            .ok()
            .flatten()
            .ok_or(PageOpError::Engine)?;
            let (expected, kept) = imported;
            progress.advance(expected.len());
            source_links += expected.iter().map(|(_, links)| links).sum::<usize>();
            output_links += kept;
            pages.extend(expected.into_iter().map(|(page, _)| page));
        }
    }
    dropped.internal_links = source_links.saturating_sub(output_links);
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
    Ok(PageOpOutput {
        bytes,
        pages,
        dropped,
        source: parts[0].0.bytes.clone(),
    })
}

/// An import order for `chunk` (positions into it) in which every page comes
/// after the pages of the chunk it links to, where the links allow it.
fn links_first(engine: &Engine, id: u64, chunk: &[usize]) -> Option<Vec<usize>> {
    let position: std::collections::HashMap<usize, usize> = chunk
        .iter()
        .enumerate()
        .map(|(position, &page)| (page, position))
        .collect();
    let targets = chunk
        .iter()
        .map(|&page| {
            internal_link_targets(engine, id, page).map(|links| {
                links
                    .into_iter()
                    .filter_map(|target| position.get(&target).copied())
                    .collect::<Vec<_>>()
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let mut order = Vec::with_capacity(chunk.len());
    let mut visited = vec![false; chunk.len()];
    for start in 0..chunk.len() {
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
    Some(order)
}

/// Give page `index` its effective `/Rotate`, `/MediaBox` and `/CropBox` as
/// its own entries, so re-parenting it cannot change them.
fn materialize_inherited(engine: &Engine, id: u64, index: usize) -> bool {
    engine
        .page(id, index, |page, api, _| unsafe {
            let raw = api.FPDFPage_GetRotation(page);
            if rotation_degrees(raw).is_none() {
                return false;
            }
            // The effective crop box: inherited /CropBox ∩ inherited /MediaBox.
            let mut bbox = FS_RECTF {
                left: 0.,
                top: 0.,
                right: 0.,
                bottom: 0.,
            };
            if api.FPDF_GetPageBoundingBox(page, &mut bbox) == 0 {
                return false;
            }
            let effective = [bbox.left, bbox.bottom, bbox.right, bbox.top];
            let (mut l, mut b, mut r, mut t) = (0f32, 0f32, 0f32, 0f32);
            let media = if api.FPDFPage_GetMediaBox(page, &mut l, &mut b, &mut r, &mut t) != 0 {
                [l, b, r, t]
            } else {
                effective
            };
            let crop = (api.FPDFPage_GetCropBox(page, &mut l, &mut b, &mut r, &mut t) != 0)
                .then_some([l, b, r, t]);
            api.FPDFPage_SetMediaBox(page, media[0], media[1], media[2], media[3]);
            match crop {
                Some(crop) => api.FPDFPage_SetCropBox(page, crop[0], crop[1], crop[2], crop[3]),
                // No own /CropBox readable: an inherited one shows as an
                // effective box smaller than the media box.
                None if effective != media => api.FPDFPage_SetCropBox(
                    page,
                    effective[0],
                    effective[1],
                    effective[2],
                    effective[3],
                ),
                None => {}
            }
            api.FPDFPage_SetRotation(page, raw);
            rotation_degrees(api.FPDFPage_GetRotation(page)) == rotation_degrees(raw)
        })
        .unwrap_or(false)
}

/// Read the pages named by `layout` (output page `i` shows source page
/// `layout[i]`, turned by `turns[layout[i]]` quarter turns), apply `edit` and
/// save the document in full. The source document is private to the
/// operation, so editing it in place changes no caller state. The saved bytes
/// are reopened and every page's ink compared with its expectation; a
/// mismatch is [`PageOpError::ContentChanged`].
fn edit_in_place(
    source: &Source,
    control: &mut OpControl<'_>,
    layout: Vec<usize>,
    turns: Vec<u16>,
    edit: impl FnOnce(&mut Engine) -> bool + Send,
) -> Result<PageOpOutput, PageOpError> {
    let id = source.document.id();
    let probe = source.probe.id();
    let output_count = layout.len();
    let mut progress = Counter::new(control, output_count)?;
    let mut pages = Vec::with_capacity(output_count);
    let mut source_links = 0;
    for chunk in layout.chunks(IMPORT_CHUNK_PAGES) {
        progress.check()?;
        let chunk: Vec<(usize, u16)> = chunk.iter().map(|&page| (page, turns[page])).collect();
        let read = with_engine(move |engine| {
            chunk
                .iter()
                .map(|&(page, turns)| expected_page(engine, (id, probe), page, turns))
                .collect::<Option<Vec<_>>>()
        })
        .ok()
        .flatten()
        .ok_or(PageOpError::Engine)?;
        progress.advance(read.len());
        source_links += read.iter().map(|(_, links)| links).sum::<usize>();
        pages.extend(read.into_iter().map(|(page, _)| page));
    }
    progress.check()?;
    let (bytes, output_links) = with_engine(move |engine| {
        if !edit(engine) {
            return None;
        }
        let links = (0..output_count)
            .map(|index| internal_link_targets(engine, id, index).map(|links| links.len()))
            .sum::<Option<usize>>()?;
        let handle = engine.document_handle(id)?;
        Some((
            save_as_copy(engine.bindings(), handle, FPDF_NO_INCREMENTAL)?,
            links,
        ))
    })
    .ok()
    .flatten()
    .ok_or(PageOpError::Engine)?;
    progress.check()?;
    let written = PdfDocument::open(bytes.clone(), None).map_err(|_| PageOpError::Engine)?;
    if written.sizes().len() != output_count {
        return Err(PageOpError::Engine);
    }
    let written_id = written.id();
    for (index, want) in pages.iter().enumerate() {
        let ink = with_engine(move |engine| page_ink_of(engine, written_id, index, 0))
            .ok()
            .flatten()
            .ok_or(PageOpError::Engine)?;
        if !ink_matches(want.ink, ink) {
            return Err(PageOpError::ContentChanged { page: index });
        }
    }
    Ok(PageOpOutput {
        bytes,
        pages,
        dropped: Dropped {
            signatures: source.signed,
            internal_links: source_links.saturating_sub(output_links),
            ..Dropped::default()
        },
        source: source.bytes.clone(),
    })
}

/// Ink of page `index` rendered at the verification width with `turns`
/// extra clockwise quarter turns, exactly as [`crate::write_output`] counts
/// it for a page whose `/Rotate` includes those turns.
fn page_ink_of(engine: &Engine, id: u64, index: usize, turns: u16) -> Option<usize> {
    engine
        .page(id, index, |page, api, _| unsafe {
            let (width, height) = (api.FPDF_GetPageWidthF(page), api.FPDF_GetPageHeightF(page));
            let size = if turns % 2 == 1 {
                PageSize {
                    width: height,
                    height: width,
                }
            } else {
                PageSize { width, height }
            };
            let (w, h) = bitmap_size(size, VERIFY_RENDER_WIDTH);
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
            Some(ink_pixels(&bgra))
        })
        .flatten()
}

/// Zero-based target pages of the internal links on page `index`: link
/// annotations whose `/Dest` or GoTo action resolves to a page of the same
/// document.
fn internal_link_targets(engine: &Engine, id: u64, index: usize) -> Option<Vec<usize>> {
    let document = engine.document_handle(id)?;
    engine.page(id, index, |page, api, _| unsafe {
        let mut targets = Vec::new();
        let mut cursor: c_int = 0;
        let mut link: FPDF_LINK = null_mut();
        while api.FPDFLink_Enumerate(page, &mut cursor, &mut link) != 0 {
            let mut dest = api.FPDFLink_GetDest(document, link);
            if dest.is_null() {
                let action = api.FPDFLink_GetAction(link);
                if !action.is_null() && api.FPDFAction_GetType(action) == PDFACTION_GOTO {
                    dest = api.FPDFAction_GetDest(document, action);
                }
            }
            if !dest.is_null() {
                let target = api.FPDFDest_GetDestPageIndex(document, dest);
                if target >= 0 {
                    targets.push(target as usize);
                }
            }
        }
        targets
    })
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
