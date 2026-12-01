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
//! look fails verification.
//!
//! [`OutputTarget::Replace`] is the exception, not the rule (see
//! [`ReplaceRefusal`]). It is allowed only for an in-place edit of a
//! [`SourceFile`] that loses nothing ([`Dropped`] is empty), of a source with
//! no signature, signature permission or form (PDFium cannot enumerate every
//! signature field, so any form fails closed), and only for the path, file
//! and bytes that file was read from. Merge, extract, split and a reorder
//! rebuilt by import are new documents and always go to a new file.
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
    ink_pixels, replace_bound, write_output, OutputCheck, OutputError, OutputTarget,
    PublishedOutput, SourceFile, VERIFY_RENDER_WIDTH,
};
use crate::render::{bitmap_size, PageSize};
use crate::save::{save_as_copy, FPDF_NO_INCREMENTAL};
use pdfium_render::prelude::{
    PdfiumLibraryBindings, FPDF_LINK, FPDF_PAGE, FPDF_PAGEOBJECT, FPDF_TEXTPAGE, FS_RECTF,
};
use std::collections::HashSet;
use std::ffi::{c_int, c_uint, c_ulong};
use std::hash::{DefaultHasher, Hash, Hasher};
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

/// `FPDF_PAGEOBJ_*` from `fpdf_edit.h`.
const PAGEOBJ_PATH: c_int = 2;
const PAGEOBJ_IMAGE: c_int = 3;
const PAGEOBJ_FORM: c_int = 5;

/// Width of the exact-pixel render that an in-place edit compares with its
/// source page, twice the safe writer's ink render.
const SHAPE_RENDER_WIDTH: u32 = 2 * VERIFY_RENDER_WIDTH;

/// Input of an in-place operation ([`reorder`], [`rotate`], [`delete`]).
/// Only a [`SourceFile`] can make its result eligible to replace that file.
#[derive(Debug, Clone)]
pub enum PageSource {
    Bytes(Vec<u8>),
    File(SourceFile),
}

impl From<Vec<u8>> for PageSource {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Bytes(bytes)
    }
}

impl From<SourceFile> for PageSource {
    fn from(file: SourceFile) -> Self {
        Self::File(file)
    }
}

impl PageSource {
    fn split(self) -> (Vec<u8>, Option<SourceFile>) {
        match self {
            Self::Bytes(bytes) => (bytes, None),
            Self::File(file) => (file.bytes().to_vec(), Some(file)),
        }
    }
}

/// Why [`OutputTarget::Replace`] is refused for an output. A new file is
/// always allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplaceRefusal {
    /// A new document (merge, extract, split, or a reorder rebuilt by
    /// import): its catalog is not the source's, so it never replaces a file.
    NewDocument,
    /// The operation was given bytes, not a [`SourceFile`].
    NotReadFromFile,
    /// The path to replace is not the one the [`SourceFile`] was read from.
    OtherFile,
    /// The source is signed, or has a signature permission (`/Perms`) or a
    /// form that could hold a signature field PDFium does not enumerate. A
    /// full rewrite would invalidate such a signature.
    MayBeSigned,
    /// The output loses something the source had ([`PageOpOutput::dropped`]).
    LosesStructure,
}

impl std::fmt::Display for ReplaceRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NewDocument => "the result is a new document, not an edit of the original",
            Self::NotReadFromFile => "the operation did not read the original from its file",
            Self::OtherFile => "the file to replace is not the one the operation read",
            Self::MayBeSigned => {
                "the original is signed or has a form; replacing it could invalidate a signature"
            }
            Self::LosesStructure => "the result loses part of the original",
        })
    }
}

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
    /// Output page `page` (zero-based) of an in-place edit would not match
    /// its source page in geometry, content or pixels, for example because
    /// it picked up different inherited resources. Internal: [`reorder`]
    /// then rebuilds the document by import.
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
    /// A source was digitally signed (PDFium counts a signature, or the file
    /// names `/Sig`, `/ByteRange`, `/Perms` or `/DocMDP`). Its signatures do
    /// not survive: an assembled output drops them with the form, and an
    /// in-place edit is a full rewrite that invalidates them.
    pub signatures: bool,
    /// A source had embedded files (`/EmbeddedFiles`), which a new document
    /// does not keep. In-place edits keep them.
    pub attachments: bool,
    /// Links to a page of the same document that lead nowhere in the output:
    /// their target page is not in it, or PDFium's import could not remap
    /// them (see `docs/pdf-tool.md`).
    pub internal_links: usize,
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
    /// The file this output may replace, or why it may not.
    pub(crate) replace: Result<SourceFile, ReplaceRefusal>,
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

    /// Why [`OutputTarget::Replace`] is refused for this output, or `None`
    /// when it may replace the [`SourceFile`] it was made from.
    pub fn replace_refusal(&self) -> Option<ReplaceRefusal> {
        self.replace.as_ref().err().copied()
    }

    /// Publish through the safe output writer (S2) with [`Self::output_check`].
    ///
    /// [`OutputTarget::Replace`] is refused with
    /// [`OutputError::ReplaceNotAllowed`] unless [`Self::replace_refusal`] is
    /// `None` and `source_path` is the path its [`SourceFile`] was read from.
    /// The file there must still be that file (Unix identity) with those
    /// bytes, otherwise the result is [`OutputError::RevisionConflict`].
    /// Nothing is written in either case.
    pub fn write(
        &self,
        source_path: &Path,
        target: &OutputTarget,
    ) -> Result<PublishedOutput, OutputError> {
        match target {
            OutputTarget::NextTo(_) => {
                write_output(source_path, target, None, &self.bytes, self.output_check())
            }
            OutputTarget::Replace => match &self.replace {
                Ok(file) => replace_bound(file, source_path, &self.bytes, self.output_check()),
                Err(refusal) => Err(OutputError::ReplaceNotAllowed(*refusal)),
            },
        }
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

/// All pages of every source, in order, in one new document. The result is
/// always written as a new file ([`ReplaceRefusal::NewDocument`]).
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
/// `FPDF_MovePages` re-parents pages, so a page could pick up a different
/// inherited `/Rotate`, page box or `/Resources`. The pages are moved in
/// place (keeping the catalog) only when every page has its own
/// `/MediaBox`; each then also gets its effective `/Rotate` and crop box as
/// its own entries. After the move, every page must match its source page
/// exactly: media and crop box, rotation, a fingerprint of its page objects
/// (Form XObjects included) and an exact-pixel render. Otherwise (an
/// inherited `/MediaBox`, which PDFium cannot read, or any mismatch) the
/// reorder is rebuilt by import, which resolves every inherited attribute.
/// That result is a new document: [`PageOpOutput::dropped`] reports what it
/// does not keep and it never replaces the original
/// ([`ReplaceRefusal::NewDocument`]). Progress then restarts for that pass.
pub fn reorder(
    source: impl Into<PageSource>,
    order: &[usize],
    control: &mut OpControl<'_>,
) -> Result<PageOpOutput, PageOpError> {
    let (bytes, file) = source.into().split();
    let source = open_source(0, bytes)?;
    let count = source.page_count();
    check_pages(order, count)?;
    if order.len() != count {
        return Err(PageOpError::NotAPermutation {
            pages: count,
            given: order.len(),
        });
    }
    let id = source.document.id();
    let own_media_boxes = with_engine(move |engine| {
        (0..count).all(|index| {
            engine
                .page(id, index, |page, api, _| {
                    own_box(api, page, PageBox::Media).is_some()
                })
                .unwrap_or(false)
        })
    })
    .map_err(|_| PageOpError::Engine)?;
    let moves: Vec<c_int> = order.iter().map(|&page| page as c_int).collect();
    let in_place = if own_media_boxes {
        edit_in_place(
            &source,
            file,
            control,
            order.to_vec(),
            vec![0; count],
            move |engine| {
                if !(0..count).all(|index| materialize_inherited(engine, id, index)) {
                    return false;
                }
                engine.document_handle(id).is_some_and(|handle| unsafe {
                    // Moving every page, in the new order, to index 0 yields exactly that order.
                    engine.bindings().FPDF_MovePages(
                        handle,
                        moves.as_ptr(),
                        moves.len() as c_ulong,
                        0,
                    ) != 0
                })
            },
        )
    } else {
        Err(PageOpError::ContentChanged { page: 0 })
    };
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
    source: impl Into<PageSource>,
    pages: &[usize],
    rotation: Rotation,
    control: &mut OpControl<'_>,
) -> Result<PageOpOutput, PageOpError> {
    let (bytes, file) = source.into().split();
    let source = open_source(0, bytes)?;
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
        file,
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
    source: impl Into<PageSource>,
    pages: &[usize],
    control: &mut OpControl<'_>,
) -> Result<PageOpOutput, PageOpError> {
    let (bytes, file) = source.into().split();
    let source = open_source(0, bytes)?;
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
    edit_in_place(
        &source,
        file,
        control,
        kept,
        vec![0; count],
        move |engine| {
            let api = engine.bindings();
            engine.document_handle(id).is_some_and(|handle| unsafe {
                let before = api.FPDF_GetPageCount(handle);
                for &page in &descending {
                    api.FPDFPage_Delete(handle, page as c_int);
                }
                api.FPDF_GetPageCount(handle) == before - descending.len() as c_int
            })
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

/// One opened source: the document the operation imports from or edits, a
/// second read-only copy that is only rendered (rendering can add generated
/// appearance streams to annotation dictionaries, which must not reach the
/// output), and the bytes both were opened from.
struct Source {
    document: PdfDocument,
    probe: PdfDocument,
    bytes: Arc<[u8]>,
    /// Signed as far as PDFium or a scan of the raw bytes can tell.
    signed: bool,
    /// Signed, or has a form or signature permission that could hold a
    /// signature PDFium does not see: never replaced by a full rewrite.
    may_be_signed: bool,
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
    // PDFium 8125 counts only signature fields listed directly in /Fields: a
    // nested field (/Kids) or a /Perms entry goes unseen. Any form therefore
    // counts as possibly signed, and a raw scan adds the uncompressed cases.
    let (counted, form) = with_engine(move |engine| {
        let api = engine.bindings();
        let handle = engine.document_handle(id)?;
        Some(unsafe {
            (
                api.FPDF_GetSignatureCount(handle) != 0,
                api.FPDF_GetFormType(handle) != 0,
            )
        })
    })
    .ok()
    .flatten()
    .ok_or(PageOpError::Engine)?;
    let signed = counted || names_signature(&shared);
    Ok(Source {
        document,
        probe,
        bytes: shared,
        signed,
        may_be_signed: signed || form,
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

/// Whether the raw file names a signature key as a PDF name token: `/Sig`,
/// `/ByteRange`, `/Perms` or `/DocMDP`. Compressed object streams can hide
/// them, which is why any form also blocks a replacement.
fn names_signature(bytes: &[u8]) -> bool {
    const KEYS: [&[u8]; 4] = [b"Sig", b"ByteRange", b"Perms", b"DocMDP"];
    let ends_name = |c: u8| c.is_ascii_whitespace() || b"()<>[]{}/%".contains(&c);
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && !ends_name(bytes[end]) && bytes[end] != 0 {
                end += 1;
            }
            if KEYS.contains(&&bytes[start..end]) {
                return true;
            }
            i = end;
        } else {
            i += 1;
        }
    }
    false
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
                    attachments: api.FPDFDoc_GetAttachmentCount(handle) > 0,
                    ..Dropped::default()
                }
            })
        })
        .ok()
        .flatten()
        .ok_or(PageOpError::Engine)?;
        dropped.outlines |= structure.outlines;
        dropped.form |= structure.form;
        dropped.attachments |= structure.attachments;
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
        replace: Err(ReplaceRefusal::NewDocument),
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

/// Give page `index`, which has its own `/MediaBox`, its effective `/Rotate`
/// and crop box as its own entries, so re-parenting it cannot change them.
fn materialize_inherited(engine: &Engine, id: u64, index: usize) -> bool {
    engine
        .page(id, index, |page, api, _| unsafe {
            let raw = api.FPDFPage_GetRotation(page);
            if rotation_degrees(raw).is_none() || own_box(api, page, PageBox::Media).is_none() {
                return false;
            }
            let Some(crop) = effective_crop(api, page) else {
                return false;
            };
            if own_box(api, page, PageBox::Crop).is_none() {
                // An inherited /CropBox, or none: the page shows `crop`
                // either way, and its own entry keeps it that way.
                api.FPDFPage_SetCropBox(page, crop[0], crop[1], crop[2], crop[3]);
            }
            api.FPDFPage_SetRotation(page, raw);
            rotation_degrees(api.FPDFPage_GetRotation(page)) == rotation_degrees(raw)
        })
        .unwrap_or(false)
}

#[derive(Clone, Copy)]
enum PageBox {
    Media,
    Crop,
}

/// The page's own `/MediaBox` or `/CropBox` entry; PDFium's getters read
/// only the page dictionary, never an inherited value.
fn own_box(api: &dyn PdfiumLibraryBindings, page: FPDF_PAGE, kind: PageBox) -> Option<[f32; 4]> {
    let (mut l, mut b, mut r, mut t) = (0f32, 0f32, 0f32, 0f32);
    let found = unsafe {
        match kind {
            PageBox::Media => api.FPDFPage_GetMediaBox(page, &mut l, &mut b, &mut r, &mut t),
            PageBox::Crop => api.FPDFPage_GetCropBox(page, &mut l, &mut b, &mut r, &mut t),
        }
    };
    (found != 0).then_some([l, b, r, t])
}

/// The visible page area: the effective (inherited) `/CropBox` clipped to the
/// effective `/MediaBox`.
fn effective_crop(api: &dyn PdfiumLibraryBindings, page: FPDF_PAGE) -> Option<[f32; 4]> {
    let mut rect = FS_RECTF {
        left: 0.,
        top: 0.,
        right: 0.,
        bottom: 0.,
    };
    (unsafe { api.FPDF_GetPageBoundingBox(page, &mut rect) } != 0).then_some([
        rect.left,
        rect.bottom,
        rect.right,
        rect.top,
    ])
}

/// What an in-place edit must leave unchanged on a page, besides its text
/// and ink: geometry, page objects and, for an unturned page, every pixel.
#[derive(Debug)]
struct PageShape {
    media: Option<[f32; 4]>,
    crop: [f32; 4],
    rotation: u16,
    /// Hash of every page object's type, bounds and kind-specific size,
    /// descending into Form XObjects.
    objects: u64,
    /// Hash of an exact BGRA render at [`SHAPE_RENDER_WIDTH`]; `None` for a
    /// page the edit turns (its render differs by design; ink still counts).
    pixels: Option<u64>,
}

impl PageShape {
    fn matches(&self, other: &Self) -> bool {
        // Re-serialized numbers may differ in the last digits.
        let close = |a: &[f32; 4], b: &[f32; 4]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.01);
        let media = match (&self.media, &other.media) {
            (Some(a), Some(b)) => close(a, b),
            (None, None) => true,
            _ => false,
        };
        media
            && close(&self.crop, &other.crop)
            && self.rotation == other.rotation
            && self.objects == other.objects
            && self.pixels == other.pixels
    }
}

fn page_shape(engine: &Engine, id: u64, index: usize, render: bool) -> Option<PageShape> {
    let pixels = if render {
        let bgra = render_page(engine, id, index, 0, SHAPE_RENDER_WIDTH)?;
        let mut hasher = DefaultHasher::new();
        bgra.hash(&mut hasher);
        Some(hasher.finish())
    } else {
        None
    };
    engine
        .page(id, index, |page, api, _| unsafe {
            let mut hasher = DefaultHasher::new();
            let count = api.FPDFPage_CountObjects(page);
            count.hash(&mut hasher);
            for k in 0..count.max(0) {
                hash_object(api, api.FPDFPage_GetObject(page, k), &mut hasher, 0)?;
            }
            Some(PageShape {
                media: own_box(api, page, PageBox::Media),
                crop: effective_crop(api, page)?,
                rotation: rotation_degrees(api.FPDFPage_GetRotation(page))?,
                objects: hasher.finish(),
                pixels,
            })
        })
        .flatten()
}

/// Hash one page object (and a Form XObject's children) into `hasher`.
unsafe fn hash_object(
    api: &dyn PdfiumLibraryBindings,
    object: FPDF_PAGEOBJECT,
    hasher: &mut DefaultHasher,
    depth: u32,
) -> Option<()> {
    if object.is_null() || depth > 64 {
        return None;
    }
    let kind = api.FPDFPageObj_GetType(object);
    kind.hash(hasher);
    let (mut l, mut b, mut r, mut t) = (0f32, 0f32, 0f32, 0f32);
    if api.FPDFPageObj_GetBounds(object, &mut l, &mut b, &mut r, &mut t) != 0 {
        for v in [l, b, r, t] {
            ((v * 100.).round() as i64).hash(hasher);
        }
    }
    match kind {
        PAGEOBJ_PATH => api.FPDFPath_CountSegments(object).hash(hasher),
        PAGEOBJ_IMAGE => {
            let (mut w, mut h): (c_uint, c_uint) = (0, 0);
            api.FPDFImageObj_GetImagePixelSize(object, &mut w, &mut h);
            (w, h).hash(hasher);
        }
        PAGEOBJ_FORM => {
            let count = api.FPDFFormObj_CountObjects(object);
            count.hash(hasher);
            for k in 0..count.max(0) {
                hash_object(
                    api,
                    api.FPDFFormObj_GetObject(object, k as c_ulong),
                    hasher,
                    depth + 1,
                )?;
            }
        }
        _ => {}
    }
    Some(())
}

/// Read the pages named by `layout` (output page `i` shows source page
/// `layout[i]`, turned by `turns[layout[i]]` quarter turns), apply `edit` and
/// save the document in full. The source document is private to the
/// operation, so editing it in place changes no caller state. The saved bytes
/// are reopened and every page compared with its source page: ink, geometry,
/// page objects and (for unturned pages) exact pixels. A mismatch is
/// [`PageOpError::ContentChanged`].
fn edit_in_place(
    source: &Source,
    file: Option<SourceFile>,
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
    let mut shapes = Vec::with_capacity(output_count);
    let mut source_links = 0;
    for chunk in layout.chunks(IMPORT_CHUNK_PAGES) {
        progress.check()?;
        let chunk: Vec<(usize, u16)> = chunk.iter().map(|&page| (page, turns[page])).collect();
        let read = with_engine(move |engine| {
            chunk
                .iter()
                .map(|&(page, turns)| {
                    let (expected, links) = expected_page(engine, (id, probe), page, turns)?;
                    let mut shape = page_shape(engine, probe, page, turns == 0)?;
                    shape.rotation = expected.rotation;
                    Some((expected, links, shape))
                })
                .collect::<Option<Vec<_>>>()
        })
        .ok()
        .flatten()
        .ok_or(PageOpError::Engine)?;
        progress.advance(read.len());
        for (page, links, shape) in read {
            source_links += links;
            pages.push(page);
            shapes.push(shape);
        }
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
    for (index, (want, shape)) in pages.iter().zip(&shapes).enumerate() {
        progress.check()?;
        let render = shape.pixels.is_some();
        let (ink, got) = with_engine(move |engine| {
            Some((
                page_ink_of(engine, written_id, index, 0)?,
                page_shape(engine, written_id, index, render)?,
            ))
        })
        .ok()
        .flatten()
        .ok_or(PageOpError::Engine)?;
        if !ink_matches(want.ink, ink) || !shape.matches(&got) {
            return Err(PageOpError::ContentChanged { page: index });
        }
    }
    progress.check()?;
    let dropped = Dropped {
        signatures: source.signed,
        internal_links: source_links.saturating_sub(output_links),
        ..Dropped::default()
    };
    let replace = if source.may_be_signed {
        Err(ReplaceRefusal::MayBeSigned)
    } else if !dropped.is_empty() {
        Err(ReplaceRefusal::LosesStructure)
    } else {
        file.ok_or(ReplaceRefusal::NotReadFromFile)
    };
    Ok(PageOpOutput {
        bytes,
        pages,
        dropped,
        replace,
    })
}

/// A BGRA render of page `index`, `width` pixels wide, with `turns` extra
/// clockwise quarter turns and annotations drawn (as `PdfDocument::render`).
fn render_page(engine: &Engine, id: u64, index: usize, turns: u16, width: u32) -> Option<Vec<u8>> {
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
            Some(bgra)
        })
        .flatten()
}

/// Ink of page `index` rendered at the verification width with `turns`
/// extra clockwise quarter turns, exactly as [`crate::write_output`] counts
/// it for a page whose `/Rotate` includes those turns.
fn page_ink_of(engine: &Engine, id: u64, index: usize, turns: u16) -> Option<usize> {
    render_page(engine, id, index, turns, VERIFY_RENDER_WIDTH).map(|bgra| ink_pixels(&bgra))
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
