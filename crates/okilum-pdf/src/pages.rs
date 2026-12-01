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
//!   metadata) is kept.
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
use crate::output::{write_output, OutputCheck, OutputError, OutputTarget, PublishedOutput};
use crate::save::{save_as_copy, FPDF_NO_INCREMENTAL};
use pdfium_render::prelude::{PdfiumLibraryBindings, FPDF_TEXTPAGE};
use std::collections::HashSet;
use std::ffi::{c_int, c_ulong};
use std::num::NonZeroUsize;
use std::ops::Range;
use std::path::Path;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};

/// Pages imported per engine job. Each job is one `FPDF_ImportPagesByIndex`
/// call; resources shared by pages of one source are copied once per call.
pub const IMPORT_CHUNK_PAGES: usize = 32;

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
}

/// What an output page must show, taken from its source page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedPage {
    /// The page text as PDFium extracts it.
    pub text: String,
    /// `/Rotate` in clockwise degrees, `0`, `90`, `180` or `270`.
    pub rotation: u16,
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
    /// expected page count, and every page the expected text and `/Rotate`.
    pub fn output_check(&self) -> OutputCheck<'_> {
        OutputCheck::new()
            .expected_pages(self.pages.len())
            .with_post_condition(move |verified| verify_pages(verified.document, &self.pages))
    }

    /// Publish through the safe output writer (S2) with [`Self::output_check`].
    pub fn write(
        &self,
        source_path: &Path,
        target: &OutputTarget,
        expected_source: Option<&[u8]>,
    ) -> Result<PublishedOutput, OutputError> {
        write_output(
            source_path,
            target,
            expected_source,
            &self.bytes,
            self.output_check(),
        )
    }
}

/// Compare every page of `document` with `expected`.
pub fn verify_pages(document: &PdfDocument, expected: &[ExpectedPage]) -> Result<(), String> {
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
    let documents = sources
        .into_iter()
        .enumerate()
        .map(|(index, bytes)| open_source(index, bytes))
        .collect::<Result<Vec<_>, _>>()?;
    let parts: Vec<(&PdfDocument, Vec<usize>)> = documents
        .iter()
        .map(|document| (document, (0..document.sizes().len()).collect()))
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
    let document = open_source(0, source)?;
    let count = document.sizes().len();
    if pages.is_empty() {
        return Err(PageOpError::EmptySelection);
    }
    check_pages(pages, count)?;
    let mut progress = Counter::new(control, pages.len())?;
    assemble(&[(&document, pages.to_vec())], &mut progress)
}

/// `source` cut into several new documents, one per part of `plan`.
pub fn split(
    source: Vec<u8>,
    plan: &Split,
    control: &mut OpControl<'_>,
) -> Result<Vec<PageOpOutput>, PageOpError> {
    let document = open_source(0, source)?;
    let count = document.sizes().len();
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
        .map(|range| assemble(&[(&document, range.collect())], &mut progress))
        .collect()
}

/// `source` with its pages in `order`: `order[i]` is the zero-based source
/// page shown at position `i`. Every page must appear exactly once.
pub fn reorder(
    source: Vec<u8>,
    order: &[usize],
    control: &mut OpControl<'_>,
) -> Result<PageOpOutput, PageOpError> {
    let document = open_source(0, source)?;
    let count = document.sizes().len();
    check_pages(order, count)?;
    if order.len() != count {
        return Err(PageOpError::NotAPermutation {
            pages: count,
            given: order.len(),
        });
    }
    let moves: Vec<c_int> = order.iter().map(|&page| page as c_int).collect();
    edit_in_place(
        &document,
        control,
        |before| order.iter().map(|&page| before[page].clone()).collect(),
        move |api, handle| unsafe {
            // Moving every page, in the new order, to index 0 yields exactly that order.
            api.FPDF_MovePages(handle, moves.as_ptr(), moves.len() as c_ulong, 0) != 0
        },
    )
}

/// `source` with the listed zero-based pages turned by `rotation`.
pub fn rotate(
    source: Vec<u8>,
    pages: &[usize],
    rotation: Rotation,
    control: &mut OpControl<'_>,
) -> Result<PageOpOutput, PageOpError> {
    let document = open_source(0, source)?;
    if pages.is_empty() {
        return Err(PageOpError::EmptySelection);
    }
    check_pages(pages, document.sizes().len())?;
    let id = document.id();
    let selected: HashSet<usize> = pages.iter().copied().collect();
    let edit_pages = pages.to_vec();
    edit_in_place_with_engine(
        &document,
        control,
        |before| {
            before
                .iter()
                .enumerate()
                .map(|(index, page)| ExpectedPage {
                    text: page.text.clone(),
                    rotation: if selected.contains(&index) {
                        rotation.apply(page.rotation)
                    } else {
                        page.rotation
                    },
                })
                .collect()
        },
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
    let document = open_source(0, source)?;
    let count = document.sizes().len();
    if pages.is_empty() {
        return Err(PageOpError::EmptySelection);
    }
    check_pages(pages, count)?;
    if pages.len() >= count {
        return Err(PageOpError::WouldRemoveAllPages);
    }
    let removed: HashSet<usize> = pages.iter().copied().collect();
    let mut descending = pages.to_vec();
    descending.sort_unstable_by(|a, b| b.cmp(a));
    edit_in_place(
        &document,
        control,
        |before| {
            before
                .iter()
                .enumerate()
                .filter(|(index, _)| !removed.contains(index))
                .map(|(_, page)| page.clone())
                .collect()
        },
        move |api, handle| unsafe {
            let before = api.FPDF_GetPageCount(handle);
            for &page in &descending {
                api.FPDFPage_Delete(handle, page as c_int);
            }
            api.FPDF_GetPageCount(handle) == before - descending.len() as c_int
        },
    )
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

fn open_source(index: usize, bytes: Vec<u8>) -> Result<PdfDocument, PageOpError> {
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

/// Import `parts` into a new document, [`IMPORT_CHUNK_PAGES`] per engine job.
fn assemble(
    parts: &[(&PdfDocument, Vec<usize>)],
    progress: &mut Counter<'_, '_>,
) -> Result<PageOpOutput, PageOpError> {
    if parts.iter().all(|(_, pages)| pages.is_empty()) {
        return Err(PageOpError::EmptySelection);
    }
    let target = PdfDocument::create_empty().ok_or(PageOpError::Engine)?;
    let target_id = target.id();
    let mut pages = Vec::new();
    let mut dropped = Dropped::default();
    for (source, indices) in parts {
        let source_id = source.id();
        let structure = with_engine(move |engine| {
            let api = engine.bindings();
            let handle = engine.document_handle(source_id)?;
            Some(unsafe {
                Dropped {
                    outlines: !api.FPDFBookmark_GetFirstChild(handle, null_mut()).is_null(),
                    form: api.FPDF_GetFormType(handle) != 0,
                }
            })
        })
        .ok()
        .flatten()
        .ok_or(PageOpError::Engine)?;
        dropped.outlines |= structure.outlines;
        dropped.form |= structure.form;
        for chunk in indices.chunks(IMPORT_CHUNK_PAGES) {
            progress.check()?;
            let chunk: Vec<c_int> = chunk.iter().map(|&page| page as c_int).collect();
            let imported = with_engine(move |engine| {
                let api = engine.bindings();
                let from = engine.document_handle(source_id)?;
                let into = engine.document_handle(target_id)?;
                unsafe {
                    let at = api.FPDF_GetPageCount(into);
                    if api.FPDF_ImportPagesByIndex(
                        into,
                        from,
                        chunk.as_ptr(),
                        chunk.len() as c_ulong,
                        at,
                    ) == 0
                        || api.FPDF_GetPageCount(into) != at + chunk.len() as c_int
                    {
                        return None;
                    }
                }
                chunk
                    .iter()
                    .map(|&page| fingerprint(engine, source_id, page as usize))
                    .collect::<Option<Vec<_>>>()
            })
            .ok()
            .flatten()
            .ok_or(PageOpError::Engine)?;
            progress.advance(imported.len());
            pages.extend(imported);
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
    Ok(PageOpOutput {
        bytes,
        pages,
        dropped,
    })
}

fn edit_in_place(
    document: &PdfDocument,
    control: &mut OpControl<'_>,
    expect: impl FnOnce(&[ExpectedPage]) -> Vec<ExpectedPage>,
    edit: impl FnOnce(&dyn PdfiumLibraryBindings, pdfium_render::prelude::FPDF_DOCUMENT) -> bool + Send,
) -> Result<PageOpOutput, PageOpError> {
    let id = document.id();
    edit_in_place_with_engine(document, control, expect, move |engine| {
        engine
            .document_handle(id)
            .is_some_and(|handle| edit(engine.bindings(), handle))
    })
}

/// Read every page's fingerprint, apply `edit` and save the document in full,
/// in one engine job after the reads. The source document is private to the
/// operation, so editing it in place changes no caller state.
fn edit_in_place_with_engine(
    document: &PdfDocument,
    control: &mut OpControl<'_>,
    expect: impl FnOnce(&[ExpectedPage]) -> Vec<ExpectedPage>,
    edit: impl FnOnce(&mut Engine) -> bool + Send,
) -> Result<PageOpOutput, PageOpError> {
    let id = document.id();
    let count = document.sizes().len();
    let mut progress = Counter::new(control, count)?;
    let mut before = Vec::with_capacity(count);
    for start in (0..count).step_by(IMPORT_CHUNK_PAGES) {
        progress.check()?;
        let end = (start + IMPORT_CHUNK_PAGES).min(count);
        let read = with_engine(move |engine| {
            (start..end)
                .map(|index| fingerprint(engine, id, index))
                .collect::<Option<Vec<_>>>()
        })
        .ok()
        .flatten()
        .ok_or(PageOpError::Engine)?;
        before.extend(read);
        progress.advance(end - start);
    }
    let pages = expect(&before);
    progress.check()?;
    let bytes = with_engine(move |engine| {
        if !edit(engine) {
            return None;
        }
        let handle = engine.document_handle(id)?;
        save_as_copy(engine.bindings(), handle, FPDF_NO_INCREMENTAL)
    })
    .ok()
    .flatten()
    .ok_or(PageOpError::Engine)?;
    Ok(PageOpOutput {
        bytes,
        pages,
        dropped: Dropped::default(),
    })
}

fn rotation_degrees(raw: c_int) -> Option<u16> {
    (0..4).contains(&raw).then(|| raw as u16 * 90)
}

/// Text and `/Rotate` of one page, read on the engine thread.
fn fingerprint(engine: &Engine, id: u64, index: usize) -> Option<ExpectedPage> {
    engine.text(id, index, |page, text, api, _| {
        let rotation = rotation_degrees(unsafe { api.FPDFPage_GetRotation(page) })?;
        Some(ExpectedPage {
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
