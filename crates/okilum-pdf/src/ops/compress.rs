//! Lossless stream compression via `lopdf` (#3883, epic #3369).
//!
//! Compresses uncompressed streams with FlateDecode while preserving document
//! structure, refusing signed, encrypted, incrementally updated, damaged-xref,
//! or oversized PDFs, and publishing a verified sibling copy only when the
//! result is strictly smaller than the source.

use crate::output::{check_cancel, verification_ink};
use crate::signatures::scan_document_signatures;
use crate::{
    write_output, OpenError, OutputCheck, OutputError, OutputTarget, PdfDocument, PublishedOutput,
    SignatureScan,
};
use lopdf::xref::XrefEntry;
use lopdf::{Dictionary, Document, LoadOptions, Object, ObjectId};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub use super::compress_scan::{
    save_scan_compressed_copy_with_cancel, ScanCompressOutcome, ScanImageReport, SCAN_JPEG_QUALITY,
    SCAN_TARGET_DPI,
};

/// Maximum input PDF size accepted for in-memory PDF compression (64 MiB).
///
/// Intermediate representations (`lopdf::Document`, source `PdfDocument`) are
/// dropped sequentially before staging and readback verification. Peak memory
/// usage is not measured; this cap bounds accepted inputs before reading.
pub const MAX_COMPRESS_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug)]
pub enum CompressError {
    Cancelled,
    Encrypted,
    Signed,
    HasRevisionHistory,
    UnsupportedXref,
    DamagedStructure(String),
    TooLarge { bytes: u64, max_bytes: u64 },
    Open(OpenError),
    Unreadable(String),
    SaveFailed(String),
    Output(OutputError),
}

impl std::fmt::Display for CompressError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("compression cancelled"),
            Self::Encrypted => f.write_str(
                "cannot compress an encrypted PDF; run Unlock first and compress the unlocked copy",
            ),
            Self::Signed => f.write_str(
                "cannot compress a signed PDF because rewriting it would invalidate its signature",
            ),
            Self::HasRevisionHistory => f.write_str("has revision history; not compressed"),
            Self::UnsupportedXref => f.write_str(
                "uses cross-reference streams or multiple xref sections; not compressed",
            ),
            Self::DamagedStructure(reason) => {
                write!(f, "PDF has damaged structure ({reason}); not compressed")
            }
            Self::TooLarge { bytes, max_bytes } => write!(
                f,
                "PDF is too large for lossless compression ({} MiB exceeds {} MiB limit)",
                bytes / (1024 * 1024),
                max_bytes / (1024 * 1024),
            ),
            Self::Open(error) => write!(f, "could not open PDF: {error:?}"),
            Self::Unreadable(reason) => write!(f, "could not read PDF structure: {reason}"),
            Self::SaveFailed(reason) => write!(f, "could not write compressed PDF: {reason}"),
            Self::Output(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for CompressError {}

/// Result of attempting lossless stream compression on a PDF file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompressOutcome {
    /// A strictly smaller, verified sibling PDF was atomically published.
    Compressed {
        published: PublishedOutput,
        original_bytes: u64,
        compressed_bytes: u64,
    },
    /// Compression produced no size reduction; no sibling copy was created.
    NoSavings {
        original_bytes: u64,
        candidate_bytes: u64,
    },
}

/// Losslessly compress streams in `bytes` and publish a verified
/// `<stem> (compressed).pdf` sibling copy when strictly smaller.
///
/// The source file is never modified. Encrypted, signed, incrementally
/// updated, damaged-xref, and oversized PDFs are refused.
pub fn save_compressed_copy_with_cancel(
    source_path: &Path,
    bytes: &[u8],
    cancel: &AtomicBool,
) -> Result<CompressOutcome, CompressError> {
    save_compressed_copy_with_limit(source_path, bytes, MAX_COMPRESS_BYTES, cancel)
}

/// Run the full lossless-compression source preflight on `bytes`:
/// size cap, raw single-classic-xref pre-scan, strict `lopdf` load,
/// structural refusals, byte-coverage + global 1:1 header/endobj check,
/// reachable-object check, and signature scan.
pub(super) fn preflight_document(
    bytes: &[u8],
    max_bytes: u64,
    cancel: &AtomicBool,
) -> Result<(Document, BTreeSet<ObjectId>), CompressError> {
    if cancel.load(Ordering::Acquire) {
        return Err(CompressError::Cancelled);
    }

    let original_bytes = bytes.len() as u64;
    if original_bytes > max_bytes {
        return Err(CompressError::TooLarge {
            bytes: original_bytes,
            max_bytes,
        });
    }

    // 1. Fail-safe raw-byte pre-scan BEFORE calling lopdf (early refusal;
    //    strict lopdf + byte-coverage checks below are authoritative).
    //    Standalone `%%EOF` / `startxref` / `xref` lines are counted over raw
    //    bytes first. Uncompressed CMap and Type 1 font streams legitimately
    //    carry such lines in their data, so a raw-count refusal is held back
    //    (`pending_line_refusal`) and re-decided on the stream-masked view only
    //    after the file passed every structural check below. Any structural
    //    failure on such a file still returns the raw-count refusal, so this
    //    relaxes nothing for files that are not fully validated.
    validate_raw_single_classic_xref(bytes)?;
    let pending_line_refusal = keyword_line_refusal(bytes).err();

    if cancel.load(Ordering::Acquire) {
        return Err(CompressError::Cancelled);
    }

    let (lopdf_doc, masked) = match strict_load_and_cover(bytes) {
        Ok(validated) => validated,
        Err(error) => return Err(pending_line_refusal.unwrap_or(error)),
    };
    if pending_line_refusal.is_some() {
        // Only in-use stream data bytes, at exact validated `/Length` spans,
        // are blanked in `masked`; the gaps, comments, xref, trailer and tail
        // stay visible, so every real revision marker is still counted.
        keyword_line_refusal(&masked)?;
    }
    drop(masked);
    let reachable = collect_reachable_objects(&lopdf_doc)?;

    // 3. Inspect signatures directly on the strictly validated document.
    match scan_document_signatures(&lopdf_doc) {
        SignatureScan::Clean => {}
        SignatureScan::Signed(_) => return Err(CompressError::Signed),
        SignatureScan::Uncertain(reason) => {
            if reason.contains("encrypted") {
                return Err(CompressError::Encrypted);
            }
            return Err(CompressError::Unreadable(reason));
        }
    }

    Ok((lopdf_doc, reachable))
}

/// Load with lopdf strict mode and verify structural invariants (single
/// classic xref section, no recovery, no ObjStm/XRef, full byte coverage of
/// every object from header to xref, global 1:1 header/endobj check). Returns
/// the document and the stream-masked copy of `bytes` used by that check.
fn strict_load_and_cover(bytes: &[u8]) -> Result<(Document, Vec<u8>), CompressError> {
    let strict_options = LoadOptions {
        strict: true,
        ..Default::default()
    };
    let lopdf_doc = match Document::load_mem_with_options(bytes, strict_options) {
        Ok(doc) => doc,
        Err(error) => {
            if matches!(
                PdfDocument::open(bytes.to_vec(), None),
                Err(OpenError::NeedsPassword)
            ) {
                return Err(CompressError::Encrypted);
            }
            return Err(CompressError::DamagedStructure(format!(
                "strict PDF parse failed: {error}"
            )));
        }
    };
    if lopdf_doc.was_encrypted() || lopdf_doc.trailer.has(b"Encrypt") {
        return Err(CompressError::Encrypted);
    }
    if lopdf_doc.xref_recovery.is_some() {
        return Err(CompressError::DamagedStructure(
            "xref table required recovery".into(),
        ));
    }
    if lopdf_doc.xref_section_count > 1 || lopdf_doc.trailer.has(b"Prev") {
        return Err(CompressError::HasRevisionHistory);
    }
    if lopdf_doc.xref_section_count != 1 {
        return Err(CompressError::DamagedStructure(format!(
            "unexpected xref section count ({})",
            lopdf_doc.xref_section_count
        )));
    }
    if lopdf_doc.trailer.has(b"XRefStm") {
        return Err(CompressError::UnsupportedXref);
    }
    if lopdf_doc.objects.values().any(is_xref_or_objstm) {
        return Err(CompressError::UnsupportedXref);
    }

    let masked = verify_xref_byte_coverage(bytes, &lopdf_doc)?;
    Ok((lopdf_doc, masked))
}

fn save_compressed_copy_with_limit(
    source_path: &Path,
    bytes: &[u8],
    max_bytes: u64,
    cancel: &AtomicBool,
) -> Result<CompressOutcome, CompressError> {
    let original_bytes = bytes.len() as u64;

    let (proposed, graph_baseline) = {
        let (mut lopdf_doc, reachable) = preflight_document(bytes, max_bytes, cancel)?;

        // 4. Losslessly compress uncompressed streams using FlateDecode, keeping any
        //    stream unchanged if compression does not make it smaller.
        let mut streams_compressed = 0usize;
        let mut compressed_stream_ids = BTreeSet::new();
        let mut original_uncompressed_hashes: BTreeMap<ObjectId, [u8; 32]> = BTreeMap::new();

        for (&id, object) in &mut lopdf_doc.objects {
            if cancel.load(Ordering::Acquire) {
                return Err(CompressError::Cancelled);
            }
            if let Object::Stream(stream) = object {
                let skip_special = matches!(
                    stream.dict.get(b"Type"),
                    Ok(Object::Name(name)) if name == b"XRef" || name == b"ObjStm"
                );
                if stream.allows_compression && !stream.is_compressed() && !skip_special {
                    let original_len = stream.content.len();
                    let original_dict = stream.dict.clone();
                    let original_content = stream.content.clone();
                    if stream.compress().is_ok() {
                        if stream.content.len() < original_len {
                            original_uncompressed_hashes
                                .insert(id, sha256_bytes(&original_content));
                            compressed_stream_ids.insert(id);
                            streams_compressed += 1;
                        } else {
                            stream.dict = original_dict;
                            stream.content = original_content;
                        }
                    }
                }
            }
        }

        if streams_compressed == 0 {
            return Ok(CompressOutcome::NoSavings {
                original_bytes,
                candidate_bytes: original_bytes,
            });
        }

        if cancel.load(Ordering::Acquire) {
            return Err(CompressError::Cancelled);
        }

        let baseline = build_object_graph_baseline(
            &lopdf_doc,
            reachable,
            &compressed_stream_ids,
            &original_uncompressed_hashes,
            &BTreeMap::new(),
        );

        let mut proposed = Vec::with_capacity(bytes.len());
        lopdf_doc
            .save_to(&mut proposed)
            .map_err(|error| CompressError::SaveFailed(error.to_string()))?;

        // `lopdf_doc` drops here before PDFium opens the source document.
        (proposed, baseline)
    };

    let candidate_bytes = proposed.len() as u64;
    if candidate_bytes >= original_bytes {
        return Ok(CompressOutcome::NoSavings {
            original_bytes,
            candidate_bytes,
        });
    }

    // 5. Open source with PDFium, capture per-page baseline, then drop PDFium source
    //    before `write_output` stages and verifies the compressed copy.
    let (expected_pages, expected_sizes, expected_outline, expected_texts, expected_ink) = {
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
        let mut expected_ink = Vec::with_capacity(expected_pages);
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
            expected_ink.push(ink);
        }
        // `source` drops here before staging/reopening the output copy.
        (
            expected_pages,
            expected_sizes,
            expected_outline,
            expected_texts,
            expected_ink,
        )
    };

    // 6. Stage in a temp file in the same directory, verify readback, and atomically publish.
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
            if let Some(index) = expected_ink
                .iter()
                .zip(verified.page_ink)
                .position(|(a, b)| a != b)
            {
                return Err(format!(
                    "page {} rendering changed after compression",
                    index + 1
                ));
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

    Ok(CompressOutcome::Compressed {
        published,
        original_bytes,
        compressed_bytes: candidate_bytes,
    })
}

/// Fail-safe raw-byte pre-scan before calling `lopdf`: refuse revision history
/// (`/Prev` in any trailer dictionary), hybrid `/XRefStm` and cross-reference
/// streams (`/Type /XRef`) so only simple, single-revision classic-xref PDFs
/// are compressed. The keyword-line counts (`keyword_line_refusal`) are run
/// separately by `preflight_document`.
fn validate_raw_single_classic_xref(bytes: &[u8]) -> Result<(), CompressError> {
    if raw_trailer_has_prev(bytes) {
        return Err(CompressError::HasRevisionHistory);
    }
    if contains_pdf_name(bytes, b"/XRefStm") || contains_type_xref(bytes) {
        return Err(CompressError::UnsupportedXref);
    }
    Ok(())
}

/// Refuse more than one `%%EOF` line (revision history), a missing
/// `startxref`, or more than one `startxref`/`xref` line (multiple sections).
/// Run over the raw bytes and, for a structurally validated file, over its
/// stream-masked copy.
fn keyword_line_refusal(bytes: &[u8]) -> Result<(), CompressError> {
    if count_eof_markers(bytes) > 1 {
        return Err(CompressError::HasRevisionHistory);
    }
    let startxref_count = count_keyword_lines(bytes, b"startxref");
    if startxref_count == 0 {
        return Err(CompressError::DamagedStructure(
            "missing or unreadable startxref".into(),
        ));
    }
    if startxref_count > 1 || count_keyword_lines(bytes, b"xref") > 1 {
        return Err(CompressError::UnsupportedXref);
    }
    Ok(())
}

/// Count standalone keyword lines (e.g. `%%EOF`, `startxref`, `xref`).
fn count_keyword_lines(bytes: &[u8], keyword: &[u8]) -> usize {
    bytes
        .split(|&b| b == b'\n' || b == b'\r')
        .filter(|line| trim_pdf_ws(line) == keyword)
        .count()
}

/// Count `%%EOF` lines in raw PDF bytes (a PDF with incremental updates has > 1).
fn count_eof_markers(bytes: &[u8]) -> usize {
    count_keyword_lines(bytes, b"%%EOF")
}

fn is_pdf_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x00 | 0x0c)
}

fn is_pdf_delimiter(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn is_pdf_boundary(b: u8) -> bool {
    is_pdf_ws(b) || is_pdf_delimiter(b)
}

fn contains_pdf_name(bytes: &[u8], name: &[u8]) -> bool {
    let mut pos = 0;
    while let Some(offset) = bytes[pos..]
        .windows(name.len())
        .position(|window| window == name)
    {
        let start = pos + offset;
        let end = start + name.len();
        let after_ok = bytes.get(end).is_none_or(|&b| is_pdf_boundary(b));
        if after_ok {
            return true;
        }
        pos = start + 1;
    }
    false
}

fn contains_type_xref(bytes: &[u8]) -> bool {
    let type_name = b"/Type";
    let xref_name = b"/XRef";
    let mut pos = 0;
    while let Some(offset) = bytes[pos..]
        .windows(type_name.len())
        .position(|window| window == type_name)
    {
        let start = pos + offset;
        let rest = skip_pdf_ws(&bytes[start + type_name.len()..]);
        if rest.starts_with(xref_name)
            && rest
                .get(xref_name.len())
                .is_none_or(|&b| is_pdf_boundary(b))
        {
            return true;
        }
        pos = start + 1;
    }
    false
}

/// Inspect every `trailer << ... >>` dictionary in raw source bytes and return
/// true if any contains a `/Prev` entry (even if an earlier `%%EOF` is missing
/// or `lopdf` would consume `/Prev` during parsing).
fn raw_trailer_has_prev(bytes: &[u8]) -> bool {
    let needle = b"trailer";
    let mut pos = 0;
    while let Some(offset) = bytes[pos..]
        .windows(needle.len())
        .position(|window| window == needle)
    {
        let start = pos + offset;
        let before_ok = start == 0 || is_pdf_boundary(bytes[start - 1]);
        let after_keyword = start + needle.len();
        let after_ok = bytes
            .get(after_keyword)
            .is_some_and(|&b| is_pdf_ws(b) || b == b'<');
        if before_ok && after_ok {
            let mut i = after_keyword;
            while i < bytes.len() && is_pdf_ws(bytes[i]) {
                i += 1;
            }
            if bytes.get(i..i + 2) == Some(b"<<") {
                let dict_start = i;
                let mut depth = 0usize;
                let mut in_string = 0usize;
                let mut escaped = false;
                while i < bytes.len() {
                    let b = bytes[i];
                    if in_string > 0 {
                        if escaped {
                            escaped = false;
                        } else if b == b'\\' {
                            escaped = true;
                        } else if b == b'(' {
                            in_string += 1;
                        } else if b == b')' {
                            in_string -= 1;
                        }
                        i += 1;
                        continue;
                    }
                    if b == b'(' {
                        in_string = 1;
                        i += 1;
                    } else if bytes.get(i..i + 2) == Some(b"<<") {
                        depth += 1;
                        i += 2;
                    } else if bytes.get(i..i + 2) == Some(b">>") {
                        depth = depth.saturating_sub(1);
                        i += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
                if contains_pdf_name(&bytes[dict_start..i], b"/Prev") {
                    return true;
                }
            }
        }
        pos = start + 1;
    }
    false
}

fn trim_pdf_ws(mut slice: &[u8]) -> &[u8] {
    while let Some(&first) = slice.first() {
        if is_pdf_ws(first) {
            slice = &slice[1..];
        } else {
            break;
        }
    }
    while let Some(&last) = slice.last() {
        if is_pdf_ws(last) {
            slice = &slice[..slice.len() - 1];
        } else {
            break;
        }
    }
    slice
}

/// Parser-driven byte-coverage completeness invariant:
///
/// 1. Require a single classic `xref` table (`CrossReferenceTable`, no
///    `XrefEntry::Compressed`) whose `startxref` points to `xref`.
/// 2. For every in-use xref entry, compute its exact `[start, end)` byte span
///    using `lopdf`'s own parsed object:
///    - Stream objects: resolve `/Length` from the parsed stream dictionary
///      (including indirect `N G R` references through `doc`), advance past the
///      stream dictionary's closing `>>`, `stream` + EOL, exact `Length` bytes,
///      optional EOL, `endstream`, whitespace/comments, and `endobj`.
///    - Non-stream objects: advance to the first boundary-delimited `endobj`
///      after the object header.
/// 3. Sort spans, refuse any overlap, require `spans.len() == doc.objects.len()`,
///    and verify every gap (`0..first`, between consecutive spans, and
///    `last..xref_offset`) contains only PDF whitespace and `%` comments.
///
/// Any unindexed object, duplicate revision, or stray junk sits in a gap and is
/// unconditionally refused.
///
/// On success returns the masked copy of `bytes` (in-use stream data blanked
/// to spaces) that the global 1:1 check ran on.
fn verify_xref_byte_coverage(bytes: &[u8], doc: &Document) -> Result<Vec<u8>, CompressError> {
    if !matches!(
        doc.reference_table.cross_reference_type,
        lopdf::xref::XrefType::CrossReferenceTable
    ) {
        return Err(CompressError::UnsupportedXref);
    }
    let xref_offset = parse_last_startxref(bytes)
        .ok_or_else(|| CompressError::DamagedStructure("missing or unreadable startxref".into()))?;
    let at_xref = skip_pdf_ws(bytes.get(xref_offset..).ok_or_else(|| {
        CompressError::DamagedStructure("startxref points past end of file".into())
    })?);
    if !at_xref.starts_with(b"xref") {
        return Err(CompressError::UnsupportedXref);
    }

    struct ObjectSpan {
        start: usize,
        header_start: usize,
        end: usize,
        id: ObjectId,
    }

    let mut spans: Vec<ObjectSpan> = Vec::new();
    let mut xref_ids: BTreeSet<ObjectId> = BTreeSet::new();
    let mut stream_body_spans: Vec<(usize, usize)> = Vec::new();
    for (&obj_num, entry) in &doc.reference_table.entries {
        match *entry {
            XrefEntry::Free | XrefEntry::UnusableFree => {}
            XrefEntry::Normal { offset, generation } => {
                let id = (obj_num, generation);
                let Some(parsed_obj) = doc.objects.get(&id) else {
                    return Err(CompressError::DamagedStructure(format!(
                        "object {obj_num} {generation} listed in xref failed to load"
                    )));
                };
                let start = offset as usize;
                if start >= xref_offset {
                    return Err(CompressError::DamagedStructure(format!(
                        "xref offset {start} for object {obj_num} {generation} is not before xref"
                    )));
                }
                let (header_start, after_header) =
                    match_obj_header(bytes, start, xref_offset, obj_num, generation).ok_or_else(
                        || {
                            CompressError::DamagedStructure(format!(
                                "xref offset {start} does not match object {obj_num} {generation}"
                            ))
                        },
                    )?;
                let end = match parsed_obj {
                    Object::Stream(stream) => {
                        let length = resolve_stream_length(doc, &stream.dict, id)?;
                        let (body_start, body_end, obj_end) =
                            find_stream_object_end(bytes, after_header, xref_offset, length, id)?;
                        stream_body_spans.push((body_start, body_end));
                        obj_end
                    }
                    _ => find_non_stream_object_end(bytes, after_header, xref_offset, id)?,
                };
                xref_ids.insert(id);
                spans.push(ObjectSpan {
                    start,
                    header_start,
                    end,
                    id,
                });
            }
            XrefEntry::Compressed { .. } => {
                return Err(CompressError::UnsupportedXref);
            }
        }
    }

    if spans.is_empty() {
        return Err(CompressError::DamagedStructure(
            "xref contains no in-use objects".into(),
        ));
    }
    let doc_ids: BTreeSet<ObjectId> = doc.objects.keys().copied().collect();
    if xref_ids != doc_ids {
        return Err(CompressError::DamagedStructure(format!(
            "xref in-use object set ({}) disagrees with parsed object set ({})",
            xref_ids.len(),
            doc_ids.len()
        )));
    }

    spans.sort_unstable_by_key(|span| (span.start, span.end));

    // Gap before the first object (header + optional binary comment).
    check_gap_ws_and_comments(&bytes[..spans[0].start], "before first object")?;

    // Gaps between consecutive objects, refusing overlaps.
    for pair in spans.windows(2) {
        let prev_end = pair[0].end;
        let next_start = pair[1].start;
        if prev_end > next_start {
            return Err(CompressError::DamagedStructure(
                "overlapping object spans in xref".into(),
            ));
        }
        check_gap_ws_and_comments(&bytes[prev_end..next_start], "between objects")?;
    }

    // Gap between the last object and the `xref` keyword.
    let last_end = spans[spans.len() - 1].end;
    check_gap_ws_and_comments(&bytes[last_end..xref_offset], "before xref")?;

    // Global 1:1 check over a masked copy of the entire file (byte 0..EOF,
    // including xref, trailer, and tail) with only in-use stream data bytes
    // replaced by spaces: every `N G obj` header and every bare `endobj` must
    // match the indexed spans 1:1 in count, position, and (id, gen).
    let mut masked = bytes.to_vec();
    for (body_start, body_end) in stream_body_spans {
        masked[body_start..body_end].fill(b' ');
    }

    let expected_headers: Vec<(usize, ObjectId)> = spans
        .iter()
        .map(|span| (span.header_start, span.id))
        .collect();
    let found_headers = find_all_obj_headers(&masked)?;
    if found_headers.len() != doc.objects.len() || found_headers != expected_headers {
        return Err(CompressError::DamagedStructure(
            "object headers in file do not match xref spans 1:1".into(),
        ));
    }

    let expected_endobjs: Vec<usize> = spans.iter().map(|span| span.end).collect();
    let found_endobjs = find_all_endobjs(&masked);
    if found_endobjs != expected_endobjs {
        return Err(CompressError::DamagedStructure(
            "`endobj` markers in file do not match xref spans 1:1".into(),
        ));
    }

    Ok(masked)
}

/// Find every `(?<![0-9])[0-9]+[ \t\r\n\f\0]+[0-9]+[ \t\r\n\f\0]+obj(?![A-Za-z0-9])`
/// match in `masked` from byte 0 to EOF.
fn find_all_obj_headers(masked: &[u8]) -> Result<Vec<(usize, ObjectId)>, CompressError> {
    let mut matches = Vec::new();
    let mut pos = 0usize;
    while pos < masked.len() {
        if masked[pos].is_ascii_digit() && (pos == 0 || !masked[pos - 1].is_ascii_digit()) {
            let mut i = pos;
            while i < masked.len() && masked[i].is_ascii_digit() {
                i += 1;
            }
            let d1_end = i;
            let w1_start = i;
            while i < masked.len() && is_pdf_ws(masked[i]) {
                i += 1;
            }
            if i > w1_start {
                let d2_start = i;
                while i < masked.len() && masked[i].is_ascii_digit() {
                    i += 1;
                }
                let d2_end = i;
                if d2_end > d2_start {
                    let w2_start = i;
                    while i < masked.len() && is_pdf_ws(masked[i]) {
                        i += 1;
                    }
                    if i > w2_start
                        && masked.get(i..i + 3) == Some(b"obj")
                        && masked
                            .get(i + 3)
                            .is_none_or(|&ch| !ch.is_ascii_alphanumeric())
                    {
                        let obj_num = std::str::from_utf8(&masked[pos..d1_end])
                            .ok()
                            .and_then(|s| s.parse::<u32>().ok())
                            .ok_or_else(|| {
                                CompressError::DamagedStructure(
                                    "object number out of range in masked scan".into(),
                                )
                            })?;
                        let gen_num = std::str::from_utf8(&masked[d2_start..d2_end])
                            .ok()
                            .and_then(|s| s.parse::<u16>().ok())
                            .ok_or_else(|| {
                                CompressError::DamagedStructure(
                                    "generation number out of range in masked scan".into(),
                                )
                            })?;
                        matches.push((pos, (obj_num, gen_num)));
                        pos = i + 3;
                        continue;
                    }
                }
            }
            pos = d1_end;
            continue;
        }
        pos += 1;
    }
    Ok(matches)
}

/// Find the end offset (`pos + 6`) of every bare `endobj` in `masked` from byte 0 to EOF.
fn find_all_endobjs(masked: &[u8]) -> Vec<usize> {
    let needle = b"endobj";
    let mut matches = Vec::new();
    let mut search = 0usize;
    while let Some(rel) = masked[search..]
        .windows(needle.len())
        .position(|w| w == needle)
    {
        let pos = search + rel;
        let before_ok = pos == 0 || !masked[pos - 1].is_ascii_alphanumeric();
        let end = pos + needle.len();
        let after_ok = masked
            .get(end)
            .is_none_or(|&ch| !ch.is_ascii_alphanumeric());
        if before_ok && after_ok {
            matches.push(end);
            search = end;
        } else {
            search = pos + 1;
        }
    }
    matches
}

fn resolve_stream_length(
    doc: &Document,
    dict: &Dictionary,
    id: ObjectId,
) -> Result<usize, CompressError> {
    let raw_len = dict.get(b"Length").map_err(|_| {
        CompressError::DamagedStructure(format!("stream {} {} missing /Length", id.0, id.1))
    })?;
    let resolved = match raw_len {
        Object::Reference(len_id) => doc.get_object(*len_id).map_err(|_| {
            CompressError::DamagedStructure(format!(
                "stream {} {} indirect /Length {} {} could not be resolved",
                id.0, id.1, len_id.0, len_id.1
            ))
        })?,
        other => other,
    };
    let Object::Integer(value) = *resolved else {
        return Err(CompressError::DamagedStructure(format!(
            "stream {} {} /Length is not an integer",
            id.0, id.1
        )));
    };
    usize::try_from(value).map_err(|_| {
        CompressError::DamagedStructure(format!(
            "stream {} {} has negative /Length ({value})",
            id.0, id.1
        ))
    })
}

fn find_stream_object_end(
    bytes: &[u8],
    after_header: usize,
    limit: usize,
    length: usize,
    id: ObjectId,
) -> Result<(usize, usize, usize), CompressError> {
    // Advance past the stream's top-level dictionary `<< ... >>`.
    let mut i = skip_ws_and_comments(bytes, after_header, limit);
    if bytes.get(i..i + 2) != Some(b"<<") {
        return Err(CompressError::DamagedStructure(format!(
            "stream {} {} missing dictionary",
            id.0, id.1
        )));
    }
    let mut depth = 0usize;
    while i < limit {
        let b = bytes[i];
        if b == b'%' {
            while i < limit && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        if b == b'(' {
            let mut paren_depth = 1usize;
            let mut escaped = false;
            i += 1;
            while i < limit && paren_depth > 0 {
                let ch = bytes[i];
                if escaped {
                    escaped = false;
                } else if ch == b'\\' {
                    escaped = true;
                } else if ch == b'(' {
                    paren_depth += 1;
                } else if ch == b')' {
                    paren_depth -= 1;
                }
                i += 1;
            }
            if paren_depth != 0 {
                return Err(CompressError::DamagedStructure(format!(
                    "stream {} {} has unterminated literal string in dictionary",
                    id.0, id.1
                )));
            }
            continue;
        }
        if bytes.get(i..i + 2) == Some(b"<<") {
            depth += 1;
            i += 2;
        } else if bytes.get(i..i + 2) == Some(b">>") {
            depth -= 1;
            i += 2;
            if depth == 0 {
                break;
            }
        } else if b == b'<' {
            i += 1;
            while i < limit && bytes[i] != b'>' {
                i += 1;
            }
            if i >= limit {
                return Err(CompressError::DamagedStructure(format!(
                    "stream {} {} has unterminated hex string in dictionary",
                    id.0, id.1
                )));
            }
            i += 1;
        } else {
            i += 1;
        }
    }
    if depth != 0 {
        return Err(CompressError::DamagedStructure(format!(
            "stream {} {} has unterminated dictionary",
            id.0, id.1
        )));
    }

    // Expect `stream` + mandatory EOL (`\r\n` or `\n`).
    i = skip_ws_and_comments(bytes, i, limit);
    if bytes.get(i..i + b"stream".len()) != Some(b"stream") {
        return Err(CompressError::DamagedStructure(format!(
            "stream {} {} missing `stream` keyword",
            id.0, id.1
        )));
    }
    i += b"stream".len();
    let body_start = if bytes.get(i..i + 2) == Some(b"\r\n") {
        i + 2
    } else if bytes.get(i) == Some(&b'\n') {
        i + 1
    } else {
        return Err(CompressError::DamagedStructure(format!(
            "stream {} {} `stream` keyword not followed by EOL",
            id.0, id.1
        )));
    };

    // Exact `/Length` bytes, optional EOL, then `endstream`, whitespace/comments, `endobj`.
    let body_end = body_start.checked_add(length).ok_or_else(|| {
        CompressError::DamagedStructure(format!("stream {} {} /Length overflow", id.0, id.1))
    })?;
    let mut pos = body_end;
    if pos > limit {
        return Err(CompressError::DamagedStructure(format!(
            "stream {} {} /Length extends past xref",
            id.0, id.1
        )));
    }
    if bytes.get(pos..pos + 2) == Some(b"\r\n") {
        pos += 2;
    } else if matches!(bytes.get(pos), Some(&b'\n' | &b'\r')) {
        pos += 1;
    }
    let endstream_end = pos + b"endstream".len();
    if endstream_end > limit
        || bytes.get(pos..endstream_end) != Some(b"endstream")
        || bytes
            .get(endstream_end)
            .is_some_and(|&ch| !is_pdf_boundary(ch))
    {
        return Err(CompressError::DamagedStructure(format!(
            "stream {} {} /Length disagrees with `endstream` position",
            id.0, id.1
        )));
    }

    let endobj_pos = skip_ws_and_comments(bytes, endstream_end, limit);
    let endobj_end = endobj_pos + b"endobj".len();
    if endobj_end > limit
        || bytes.get(endobj_pos..endobj_end) != Some(b"endobj")
        || bytes
            .get(endobj_end)
            .is_some_and(|&ch| !is_pdf_boundary(ch))
    {
        return Err(CompressError::DamagedStructure(format!(
            "stream {} {} missing `endobj` after `endstream`",
            id.0, id.1
        )));
    }
    Ok((body_start, body_end, endobj_end))
}

fn find_non_stream_object_end(
    bytes: &[u8],
    after_header: usize,
    limit: usize,
    id: ObjectId,
) -> Result<usize, CompressError> {
    let needle = b"endobj";
    let mut search = after_header;
    while let Some(rel) = bytes[search..limit]
        .windows(needle.len())
        .position(|w| w == needle)
    {
        let pos = search + rel;
        let before_ok = pos == after_header || is_pdf_boundary(bytes[pos - 1]);
        let end = pos + needle.len();
        let after_ok = bytes.get(end).is_none_or(|&ch| is_pdf_boundary(ch));
        if before_ok && after_ok {
            return Ok(end);
        }
        search = pos + 1;
    }
    Err(CompressError::DamagedStructure(format!(
        "object {} {} missing `endobj`",
        id.0, id.1
    )))
}

fn skip_ws_and_comments(bytes: &[u8], mut i: usize, limit: usize) -> usize {
    while i < limit {
        let b = bytes[i];
        if is_pdf_ws(b) {
            i += 1;
        } else if b == b'%' {
            while i < limit && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
        } else {
            break;
        }
    }
    i
}

fn check_gap_ws_and_comments(gap: &[u8], label: &str) -> Result<(), CompressError> {
    let end = skip_ws_and_comments(gap, 0, gap.len());
    if end != gap.len() {
        return Err(CompressError::DamagedStructure(format!(
            "unindexed data in gap {label}"
        )));
    }
    Ok(())
}

fn match_obj_header(
    bytes: &[u8],
    offset: usize,
    limit: usize,
    obj_num: u32,
    generation: u16,
) -> Option<(usize, usize)> {
    let mut i = offset;
    while i < limit && is_pdf_ws(bytes[i]) {
        i += 1;
    }
    let header_start = i;
    let n1 = bytes[i..limit]
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if n1 == 0 {
        return None;
    }
    let parsed_num = std::str::from_utf8(&bytes[i..i + n1])
        .ok()?
        .parse::<u32>()
        .ok()?;
    if parsed_num != obj_num {
        return None;
    }
    i += n1;
    let ws1 = i;
    while i < limit && is_pdf_ws(bytes[i]) {
        i += 1;
    }
    if i == ws1 {
        return None;
    }
    let n2 = bytes[i..limit]
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if n2 == 0 {
        return None;
    }
    let parsed_gen = std::str::from_utf8(&bytes[i..i + n2])
        .ok()?
        .parse::<u16>()
        .ok()?;
    if parsed_gen != generation {
        return None;
    }
    i += n2;
    let ws2 = i;
    while i < limit && is_pdf_ws(bytes[i]) {
        i += 1;
    }
    if i == ws2 {
        return None;
    }
    let end = i + b"obj".len();
    if end > limit || bytes.get(i..end) != Some(b"obj") {
        return None;
    }
    if bytes.get(end).is_some_and(|&ch| !is_pdf_boundary(ch)) {
        return None;
    }
    Some((header_start, end))
}

fn skip_pdf_ws(mut slice: &[u8]) -> &[u8] {
    while let Some(&first) = slice.first() {
        if matches!(first, b' ' | b'\t' | b'\r' | b'\n' | 0x00 | 0x0c) {
            slice = &slice[1..];
        } else {
            break;
        }
    }
    slice
}

fn parse_last_startxref(bytes: &[u8]) -> Option<usize> {
    let needle = b"startxref";
    let pos = bytes
        .windows(needle.len())
        .rposition(|window| window == needle)?;
    let rest = skip_pdf_ws(&bytes[pos + needle.len()..]);
    let digits_len = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    if digits_len == 0 {
        return None;
    }
    std::str::from_utf8(&rest[..digits_len]).ok()?.parse().ok()
}

/// Walk all indirect references reachable from the trailer (Catalog, Pages,
/// Names/EmbeddedFiles, AcroForm, Annots, Outlines, Metadata, Info, etc.) and
/// fail closed if any referenced object is missing.
fn collect_reachable_objects(doc: &Document) -> Result<BTreeSet<ObjectId>, CompressError> {
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();

    for (_, value) in doc.trailer.iter() {
        enqueue_references(value, &mut queue);
    }

    while let Some(id) = queue.pop_front() {
        if !visited.insert(id) {
            continue;
        }
        let Some(object) = doc.objects.get(&id) else {
            return Err(CompressError::DamagedStructure(format!(
                "referenced object {} {} is missing",
                id.0, id.1
            )));
        };
        enqueue_references(object, &mut queue);
    }

    Ok(visited)
}

fn enqueue_references(object: &Object, queue: &mut VecDeque<ObjectId>) {
    match object {
        Object::Reference(id) => queue.push_back(*id),
        Object::Array(items) => {
            for item in items {
                enqueue_references(item, queue);
            }
        }
        Object::Dictionary(dict) => {
            for (_, value) in dict.iter() {
                enqueue_references(value, queue);
            }
        }
        Object::Stream(stream) => {
            for (_, value) in stream.dict.iter() {
                enqueue_references(value, queue);
            }
        }
        _ => {}
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct RecompressedImageMeta {
    pub(super) original_width: u32,
    pub(super) original_height: u32,
    pub(super) new_width: u32,
    pub(super) new_height: u32,
    pub(super) raw_hash: [u8; 32],
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ObjectDigest {
    Value([u8; 32]),
    CompressedStream {
        dict_hash: [u8; 32],
        decoded_hash: [u8; 32],
    },
    RecompressedImage {
        dict_hash: [u8; 32],
        original_width: u32,
        original_height: u32,
        new_width: u32,
        new_height: u32,
        raw_hash: [u8; 32],
    },
    UnchangedStream {
        dict_hash: [u8; 32],
        raw_hash: [u8; 32],
    },
}

pub(super) struct ObjectGraphBaseline {
    trailer_hash: [u8; 32],
    reachable: BTreeSet<ObjectId>,
    objects: BTreeMap<ObjectId, ObjectDigest>,
}

fn hash_semantic_trailer(trailer: &Dictionary) -> [u8; 32] {
    let mut buf = Vec::new();
    buf.push(b'T');
    let mut entries: Vec<(&[u8], &Object)> = trailer
        .iter()
        .filter(|(key, _)| !matches!(key.as_slice(), b"Size" | b"Prev" | b"XRefStm"))
        .map(|(k, v)| (k.as_slice(), v))
        .collect();
    entries.sort_by_key(|(a, _)| *a);
    buf.extend_from_slice(&(entries.len() as u64).to_be_bytes());
    for (key, value) in entries {
        buf.extend_from_slice(&(key.len() as u64).to_be_bytes());
        buf.extend_from_slice(key);
        encode_object(value, &mut buf);
    }
    sha256_bytes(&buf)
}

fn is_xref_or_objstm(object: &Object) -> bool {
    matches!(
        object,
        Object::Stream(stream)
            if matches!(
                stream.dict.get(b"Type"),
                Ok(Object::Name(name)) if name == b"XRef" || name == b"ObjStm"
            )
    )
}

pub(super) fn build_object_graph_baseline(
    doc: &Document,
    reachable: BTreeSet<ObjectId>,
    compressed_stream_ids: &BTreeSet<ObjectId>,
    original_uncompressed_hashes: &BTreeMap<ObjectId, [u8; 32]>,
    recompressed_images: &BTreeMap<ObjectId, RecompressedImageMeta>,
) -> ObjectGraphBaseline {
    let mut objects = BTreeMap::new();
    for (&id, object) in &doc.objects {
        if is_xref_or_objstm(object) && !reachable.contains(&id) {
            continue;
        }
        let digest = match object {
            Object::Stream(stream) => {
                if let Some(meta) = recompressed_images.get(&id) {
                    ObjectDigest::RecompressedImage {
                        dict_hash: hash_recompressed_image_dict(&stream.dict),
                        original_width: meta.original_width,
                        original_height: meta.original_height,
                        new_width: meta.new_width,
                        new_height: meta.new_height,
                        raw_hash: meta.raw_hash,
                    }
                } else if compressed_stream_ids.contains(&id) {
                    ObjectDigest::CompressedStream {
                        dict_hash: hash_dict(&stream.dict, true),
                        decoded_hash: original_uncompressed_hashes[&id],
                    }
                } else {
                    ObjectDigest::UnchangedStream {
                        dict_hash: hash_dict(&stream.dict, false),
                        raw_hash: sha256_bytes(&stream.content),
                    }
                }
            }
            other => ObjectDigest::Value(hash_object(other)),
        };
        objects.insert(id, digest);
    }
    ObjectGraphBaseline {
        trailer_hash: hash_semantic_trailer(&doc.trailer),
        reachable,
        objects,
    }
}

pub(super) fn verify_object_graph_baseline(
    reopened: &Document,
    baseline: &ObjectGraphBaseline,
) -> Result<(), String> {
    if hash_semantic_trailer(&reopened.trailer) != baseline.trailer_hash {
        return Err("trailer entries changed after compression".into());
    }
    let reopened_reachable = collect_reachable_objects(reopened)
        .map_err(|error| format!("reopened PDF object graph is incomplete: {error}"))?;
    if reopened_reachable != baseline.reachable {
        return Err(format!(
            "reachable object graph changed ({} objects vs expected {})",
            reopened_reachable.len(),
            baseline.reachable.len()
        ));
    }
    let reopened_non_container_count = reopened
        .objects
        .iter()
        .filter(|(id, obj)| !is_xref_or_objstm(obj) || reopened_reachable.contains(id))
        .count();
    if reopened_non_container_count != baseline.objects.len() {
        return Err(format!(
            "live object count changed ({} vs expected {})",
            reopened_non_container_count,
            baseline.objects.len()
        ));
    }

    for (&id, expected) in &baseline.objects {
        let Some(got) = reopened.objects.get(&id) else {
            return Err(format!("object {} {} was dropped", id.0, id.1));
        };
        match (expected, got) {
            (
                ObjectDigest::CompressedStream {
                    dict_hash,
                    decoded_hash,
                },
                Object::Stream(stream),
            ) => {
                if hash_dict(&stream.dict, true) != *dict_hash {
                    return Err(format!(
                        "compressed stream {} {} dictionary changed",
                        id.0, id.1
                    ));
                }
                let decoded = stream.decompressed_content().map_err(|error| {
                    format!(
                        "compressed stream {} {} failed to decompress: {error}",
                        id.0, id.1
                    )
                })?;
                if sha256_bytes(&decoded) != *decoded_hash {
                    return Err(format!(
                        "compressed stream {} {} decoded bytes changed",
                        id.0, id.1
                    ));
                }
            }
            (
                ObjectDigest::RecompressedImage {
                    dict_hash,
                    original_width,
                    original_height,
                    new_width,
                    new_height,
                    raw_hash,
                },
                Object::Stream(stream),
            ) => {
                if hash_recompressed_image_dict(&stream.dict) != *dict_hash {
                    return Err(format!(
                        "recompressed image {} {} dictionary changed unexpectedly",
                        id.0, id.1
                    ));
                }
                if !matches!(
                    stream.dict.get(b"Filter"),
                    Ok(Object::Name(name)) if name == b"DCTDecode"
                ) {
                    return Err(format!(
                        "recompressed image {} {} does not use DCTDecode",
                        id.0, id.1
                    ));
                }
                let got_width = stream
                    .dict
                    .get(b"Width")
                    .ok()
                    .and_then(|o| o.as_i64().ok())
                    .and_then(|v| u32::try_from(v).ok());
                let got_height = stream
                    .dict
                    .get(b"Height")
                    .ok()
                    .and_then(|o| o.as_i64().ok())
                    .and_then(|v| u32::try_from(v).ok());
                if got_width != Some(*new_width) || got_height != Some(*new_height) {
                    return Err(format!(
                        "recompressed image {} {} dimensions {:?}x{:?} != expected {}x{}",
                        id.0, id.1, got_width, got_height, new_width, new_height
                    ));
                }
                if !super::compress_scan::aspect_ratios_match(
                    *original_width,
                    *original_height,
                    *new_width,
                    *new_height,
                ) {
                    return Err(format!(
                        "recompressed image {} {} aspect ratio drifted ({}x{} -> {}x{})",
                        id.0, id.1, original_width, original_height, new_width, new_height
                    ));
                }
                if sha256_bytes(&stream.content) != *raw_hash {
                    return Err(format!(
                        "recompressed image {} {} stream bytes changed",
                        id.0, id.1
                    ));
                }
            }
            (
                ObjectDigest::UnchangedStream {
                    dict_hash,
                    raw_hash,
                },
                Object::Stream(stream),
            ) => {
                if hash_dict(&stream.dict, false) != *dict_hash {
                    return Err(format!("stream {} {} dictionary changed", id.0, id.1));
                }
                if sha256_bytes(&stream.content) != *raw_hash {
                    return Err(format!("stream {} {} raw bytes changed", id.0, id.1));
                }
            }
            (ObjectDigest::Value(expected_hash), other) if !matches!(other, Object::Stream(_)) => {
                if hash_object(other) != *expected_hash {
                    return Err(format!("object {} {} content changed", id.0, id.1));
                }
            }
            _ => {
                return Err(format!("object {} {} kind changed", id.0, id.1));
            }
        }
    }

    Ok(())
}

fn hash_recompressed_image_dict(dict: &Dictionary) -> [u8; 32] {
    let mut buf = Vec::new();
    encode_dict_excluding(
        dict,
        &[b"Length", b"Filter", b"DecodeParms", b"Width", b"Height"],
        &mut buf,
    );
    sha256_bytes(&buf)
}

fn hash_dict(dict: &Dictionary, ignore_compression_keys: bool) -> [u8; 32] {
    let mut buf = Vec::new();
    encode_dict(dict, ignore_compression_keys, &mut buf);
    sha256_bytes(&buf)
}

fn hash_object(object: &Object) -> [u8; 32] {
    let mut buf = Vec::new();
    encode_object(object, &mut buf);
    sha256_bytes(&buf)
}

fn encode_dict(dict: &Dictionary, ignore_compression_keys: bool, out: &mut Vec<u8>) {
    if ignore_compression_keys {
        encode_dict_excluding(dict, &[b"Length", b"Filter"], out);
    } else {
        encode_dict_excluding(dict, &[b"Length"], out);
    }
}

fn encode_dict_excluding(dict: &Dictionary, excluded: &[&[u8]], out: &mut Vec<u8>) {
    out.push(b'D');
    let mut entries: Vec<(&[u8], &Object)> = dict
        .iter()
        .filter(|(key, _)| !excluded.contains(&key.as_slice()))
        .map(|(k, v)| (k.as_slice(), v))
        .collect();
    entries.sort_by_key(|(a, _)| *a);
    out.extend_from_slice(&(entries.len() as u64).to_be_bytes());
    for (key, value) in entries {
        out.extend_from_slice(&(key.len() as u64).to_be_bytes());
        out.extend_from_slice(key);
        encode_object(value, out);
    }
}

fn encode_object(object: &Object, out: &mut Vec<u8>) {
    match object {
        Object::Null => out.push(b'0'),
        Object::Boolean(value) => {
            out.push(b'B');
            out.push(u8::from(*value));
        }
        Object::Integer(value) => {
            out.push(b'I');
            out.extend_from_slice(&value.to_be_bytes());
        }
        Object::Real(value) => {
            out.push(b'R');
            out.extend_from_slice(&value.to_bits().to_be_bytes());
        }
        Object::Name(name) => {
            out.push(b'N');
            out.extend_from_slice(&(name.len() as u64).to_be_bytes());
            out.extend_from_slice(name);
        }
        Object::String(bytes, _) => {
            out.push(b'S');
            out.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
            out.extend_from_slice(bytes);
        }
        Object::Array(items) => {
            out.push(b'A');
            out.extend_from_slice(&(items.len() as u64).to_be_bytes());
            for item in items {
                encode_object(item, out);
            }
        }
        Object::Dictionary(dict) => encode_dict(dict, false, out),
        Object::Reference((num, gen)) => {
            out.push(b'P');
            out.extend_from_slice(&num.to_be_bytes());
            out.extend_from_slice(&gen.to_be_bytes());
        }
        Object::Stream(stream) => {
            out.push(b'M');
            encode_dict(&stream.dict, false, out);
            out.extend_from_slice(&(stream.content.len() as u64).to_be_bytes());
            out.extend_from_slice(&stream.content);
        }
    }
}

/// Pure-Rust SHA-256 (FIPS 180-4) without adding any new crate dependency.
pub(super) fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{dictionary, Stream};

    fn sha256_hex(data: &[u8]) -> String {
        sha256_bytes(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn build_two_page_pdf(compress_streams: bool, with_outline: bool) -> Vec<u8> {
        let mut doc = Document::with_version("1.4");
        doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let resources_id = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let padding = "% ".to_string() + &"X".repeat(72) + "\n";
        let repeated_padding = padding.repeat(400);

        let mut page_ids = Vec::new();
        for page_no in 1..=2 {
            let content_text = format!(
                "BT /F1 24 Tf 72 700 Td (Lossless page {page_no}) Tj ET\n{repeated_padding}"
            );
            let mut stream = Stream::new(dictionary! {}, content_text.into_bytes());
            if compress_streams {
                stream.compress().unwrap();
            }
            let content_id = doc.add_object(stream);
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => resources_id,
                "Contents" => content_id,
            });
            page_ids.push(page_id);
        }

        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => page_ids.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
                "Count" => 2,
            }),
        );

        let mut catalog = dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        };
        if with_outline {
            let outline_root = doc.new_object_id();
            let item1 = doc.add_object(dictionary! {
                "Title" => Object::string_literal("Chapter One"),
                "Parent" => outline_root,
                "Dest" => vec![page_ids[0].into(), Object::Name(b"XYZ".to_vec()), 0.into(), 792.into(), 0.into()],
            });
            doc.objects.insert(
                outline_root,
                Object::Dictionary(dictionary! {
                    "Type" => "Outlines",
                    "First" => item1,
                    "Last" => item1,
                    "Count" => 1,
                }),
            );
            catalog.set("Outlines", outline_root);
        }

        let catalog_id = doc.add_object(catalog);
        doc.trailer.set("Root", catalog_id);
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        out
    }

    fn attach_embedded_file(bytes: &[u8], payload: &[u8]) -> (Vec<u8>, ObjectId) {
        let mut doc = Document::load_mem(bytes).unwrap();
        let ef_stream_id = doc.add_object(Stream::new(
            dictionary! { "Type" => "EmbeddedFile" },
            payload.to_vec(),
        ));
        let filespec_id = doc.add_object(dictionary! {
            "Type" => "Filespec",
            "F" => Object::string_literal("receipt.txt"),
            "EF" => dictionary! { "F" => ef_stream_id },
        });
        let ef_tree_id = doc.add_object(dictionary! {
            "Names" => vec![Object::string_literal("receipt.txt"), filespec_id.into()],
        });
        let names_id = doc.add_object(dictionary! {
            "EmbeddedFiles" => ef_tree_id,
        });
        let catalog_id = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
        doc.get_object_mut(catalog_id)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Names", names_id);
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        (out, ef_stream_id)
    }

    #[test]
    fn compresses_uncompressed_streams_and_keeps_original_identical() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("Report.pdf");
        let original = build_two_page_pdf(false, true);
        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let outcome =
            save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false)).unwrap();
        let CompressOutcome::Compressed {
            published,
            original_bytes,
            compressed_bytes,
        } = outcome
        else {
            panic!("expected Compressed outcome, got {outcome:?}");
        };

        assert_eq!(original_bytes, original.len() as u64);
        assert!(compressed_bytes < original_bytes);
        assert_eq!(
            published.path.file_name().unwrap().to_str().unwrap(),
            "Report (compressed).pdf"
        );
        assert_eq!(published.pages, 2);

        // Original must stay byte-identical.
        let after_source = std::fs::read(&source).unwrap();
        assert_eq!(sha256_hex(&after_source), original_sha);

        // Published file is strictly smaller, valid, and preserves text and outline.
        let compressed_on_disk = std::fs::read(&published.path).unwrap();
        assert_eq!(compressed_on_disk.len() as u64, compressed_bytes);
        let reopened = PdfDocument::open(compressed_on_disk, None).unwrap();
        assert_eq!(reopened.sizes().len(), 2);
        assert_eq!(reopened.page_text(0).unwrap().trim(), "Lossless page 1");
        assert_eq!(reopened.page_text(1).unwrap().trim(), "Lossless page 2");
        assert_eq!(reopened.outline().len(), 1);
        assert_eq!(reopened.outline()[0].title, "Chapter One");
    }

    #[test]
    fn preserves_embedded_file_attachment_in_compressed_copy() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("WithAttachment.pdf");
        let payload = b"important receipt data 2026-12-14";
        let (original, ef_id) = attach_embedded_file(&build_two_page_pdf(false, false), payload);
        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let outcome =
            save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false)).unwrap();
        let CompressOutcome::Compressed { published, .. } = outcome else {
            panic!("expected Compressed outcome, got {outcome:?}");
        };
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);

        let reopened = Document::load_mem(&std::fs::read(&published.path).unwrap()).unwrap();
        let stream = reopened.get_object(ef_id).unwrap().as_stream().unwrap();
        let decoded = stream
            .decompressed_content()
            .unwrap_or_else(|_| stream.content.clone());
        assert_eq!(decoded, payload);
    }

    #[test]
    fn refuses_damaged_xref_that_would_drop_attachment() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("DamagedXref.pdf");
        let (mut original, ef_id) =
            attach_embedded_file(&build_two_page_pdf(false, false), b"attachment-body");

        // Corrupt the xref table offset of the embedded-file object so lopdf's lenient
        // loader skips that object instead of loading it.
        let parsed = Document::load_mem(&original).unwrap();
        let XrefEntry::Normal { offset, .. } = parsed.reference_table.entries[&ef_id.0] else {
            panic!("expected normal xref entry for attachment");
        };
        let old_entry = format!("{offset:010} 00000 n");
        let bad_entry = format!("{:010} 00000 n", offset.saturating_add(12));
        let pos = original
            .windows(old_entry.len())
            .rposition(|w| w == old_entry.as_bytes())
            .expect("xref entry found");
        original[pos..pos + bad_entry.len()].copy_from_slice(bad_entry.as_bytes());

        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let err = save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false))
            .unwrap_err();
        assert!(
            matches!(err, CompressError::DamagedStructure(_)),
            "expected DamagedStructure, got {err:?}"
        );
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);
    }

    #[test]
    fn refuses_damaged_supplemental_xref_stream() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("HybridXrefStm.pdf");
        let base = build_two_page_pdf(false, false);

        // Inject a damaged supplemental /XRefStm pointer into the classic trailer dictionary.
        let needle = b"trailer\n<<";
        let pos = base
            .windows(needle.len())
            .rposition(|w| w == needle)
            .or_else(|| {
                base.windows(b"trailer <<".len())
                    .rposition(|w| w == b"trailer <<")
            })
            .expect("classic trailer found");
        let dict_open = base[pos..].windows(2).position(|w| w == b"<<").unwrap() + pos + 2;
        let mut original = Vec::with_capacity(base.len() + 24);
        original.extend_from_slice(&base[..dict_open]);
        original.extend_from_slice(b" /XRefStm 999999");
        original.extend_from_slice(&base[dict_open..]);

        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let err = save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false))
            .unwrap_err();
        assert!(
            matches!(err, CompressError::UnsupportedXref),
            "expected UnsupportedXref, got {err:?}"
        );
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);
    }

    #[test]
    fn refuses_escaped_xrefstm_with_damaged_supplemental_stream() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("EscapedXrefStm.pdf");
        let base = build_two_page_pdf(false, false);

        // Use a valid PDF name escape (/XRef#53tm) pointing to a damaged supplemental stream
        // so any literal raw scan would miss it, and strict lopdf + decoded checks must refuse it.
        let needle = b"trailer\n<<";
        let pos = base
            .windows(needle.len())
            .rposition(|w| w == needle)
            .or_else(|| {
                base.windows(b"trailer <<".len())
                    .rposition(|w| w == b"trailer <<")
            })
            .expect("classic trailer found");
        let dict_open = base[pos..].windows(2).position(|w| w == b"<<").unwrap() + pos + 2;
        let mut original = Vec::with_capacity(base.len() + 28);
        original.extend_from_slice(&base[..dict_open]);
        original.extend_from_slice(b" /XRef#53tm 999999");
        original.extend_from_slice(&base[dict_open..]);

        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let err = save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false))
            .unwrap_err();
        assert!(
            matches!(
                err,
                CompressError::UnsupportedXref | CompressError::DamagedStructure(_)
            ),
            "expected UnsupportedXref or DamagedStructure, got {err:?}"
        );
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);
    }

    #[test]
    fn refuses_escaped_prev_with_comment_after_trailer() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("EscapedPrevComment.pdf");
        let base = build_two_page_pdf(false, false);

        // Append an incremental revision with a comment after `trailer`, an escaped
        // `/P#72ev` key, and a damaged earlier `%%EOF` marker.
        let prev_xref = parse_last_startxref(&base).unwrap();
        let parsed = Document::load_mem(&base).unwrap();
        let root_ref = parsed.trailer.get(b"Root").unwrap().as_reference().unwrap();
        let size = parsed.trailer.get(b"Size").unwrap().as_i64().unwrap();
        let mut original = base;
        let eof_pos = original
            .windows(5)
            .rposition(|w| w == b"%%EOF")
            .expect("initial %%EOF");
        original[eof_pos..eof_pos + 5].copy_from_slice(b"%XXXX");
        let new_xref_offset = original.len();
        let update = format!(
            "\nxref\n0 1\n0000000000 65535 f \ntrailer % comment between keyword and dict\n<< /Size {size} /Root {} {} R /P#72ev {prev_xref} >>\nstartxref\n{new_xref_offset}\n%%EOF\n",
            root_ref.0, root_ref.1
        );
        original.extend_from_slice(update.as_bytes());
        assert_eq!(count_eof_markers(&original), 1);

        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let err = save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false))
            .unwrap_err();
        assert!(
            matches!(
                err,
                CompressError::HasRevisionHistory
                    | CompressError::UnsupportedXref
                    | CompressError::DamagedStructure(_)
            ),
            "expected refusal for escaped /Prev with comment, got {err:?}"
        );
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);
    }

    #[test]
    fn refuses_private_stream_name_followed_by_unindexed_object() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("PrivateStreamName.pdf");

        // Build the reviewer's exact structure:
        // Catalog 1 (ending with `/Private /stream`), unindexed object 5 physically
        // between catalog 1 and pages 2, page 3, and compressible content stream 4
        // (16 KiB trailing spaces), with correct xref offsets for objects 1..=4 only.
        let mut content = b"q 0 0 1 rg 72 700 100 40 re f Q\n".to_vec();
        content.extend(std::iter::repeat_n(b' ', 16 * 1024));

        let mut original = Vec::new();
        original.extend_from_slice(b"%PDF-1.4\n");

        let off1 = original.len();
        original.extend_from_slice(
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R /Private /stream >>\nendobj\n",
        );

        // Unindexed object 5 physically between catalog 1 and pages 2.
        original.extend_from_slice(b"5 0 obj\n(unique user data)\nendobj\n");

        let off2 = original.len();
        original.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");

        let off3 = original.len();
        original.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>\nendobj\n",
        );

        let off4 = original.len();
        original.extend_from_slice(
            format!("4 0 obj\n<< /Length {} >>\nstream\n", content.len()).as_bytes(),
        );
        original.extend_from_slice(&content);
        original.extend_from_slice(b"\nendstream\nendobj\n");

        let xref_off = original.len();
        original.extend_from_slice(
            format!(
                "xref\n0 5\n0000000000 65535 f \n{off1:010} 00000 n \n{off2:010} 00000 n \n{off3:010} 00000 n \n{off4:010} 00000 n \ntrailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n"
            )
            .as_bytes(),
        );

        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let err = save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false))
            .unwrap_err();
        assert!(
            matches!(err, CompressError::DamagedStructure(_)),
            "expected DamagedStructure for unindexed object after /Private /stream, got {err:?}"
        );
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);
    }

    #[test]
    fn refuses_duplicate_object_number_across_revisions() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("DuplicateObj.pdf");
        let base = build_two_page_pdf(false, false);

        // Insert a stale historical copy of object 1 before the single xref table,
        // without adding /Prev or a second xref/%%EOF, so only the raw `N G obj`
        // completeness invariant catches the duplicate object number.
        let xref_pos = parse_last_startxref(&base).unwrap();
        let mut original = Vec::with_capacity(base.len() + 64);
        original.extend_from_slice(&base[..xref_pos]);
        original.extend_from_slice(b"1 0 obj\n<< /Type /StaleRevision >>\nendobj\n");
        original.extend_from_slice(&base[xref_pos..]);

        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let err = save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false))
            .unwrap_err();
        assert!(
            matches!(
                err,
                CompressError::HasRevisionHistory | CompressError::DamagedStructure(_)
            ),
            "expected refusal for duplicate object number, got {err:?}"
        );
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);
    }

    #[test]
    fn refuses_array_length_followed_by_unindexed_object() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("ArrayLengthHole.pdf");

        // Reviewer's exact r5 structure:
        // Stream 4 has `<< /Length 16416 /Private [/Length 16470] >>`, followed by
        // the real endstream/endobj, an unindexed `5 0 obj`, and `% endstream endobj`.
        let mut content = b"q 0 0 1 rg 72 700 100 40 re f Q\n".to_vec();
        content.extend(std::iter::repeat_n(b' ', 16 * 1024));
        assert_eq!(content.len(), 16416);

        let mut original = Vec::new();
        original.extend_from_slice(b"%PDF-1.4\n");

        let off1 = original.len();
        original.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

        let off2 = original.len();
        original.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");

        let off3 = original.len();
        original.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>\nendobj\n",
        );

        let off4 = original.len();
        original
            .extend_from_slice(b"4 0 obj\n<< /Length 16416 /Private [/Length 16470] >>\nstream\n");
        original.extend_from_slice(&content);
        original.extend_from_slice(
            b"\nendstream\nendobj\n5 0 obj\n(unique user data)\nendobj\n% endstream endobj\n",
        );

        let xref_off = original.len();
        original.extend_from_slice(
            format!(
                "xref\n0 5\n0000000000 65535 f \n{off1:010} 00000 n \n{off2:010} 00000 n \n{off3:010} 00000 n \n{off4:010} 00000 n \ntrailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n"
            )
            .as_bytes(),
        );

        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let err = save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false))
            .unwrap_err();
        assert!(
            matches!(err, CompressError::DamagedStructure(_)),
            "expected DamagedStructure for array /Length + unindexed object, got {err:?}"
        );
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);
    }

    #[test]
    fn refuses_unindexed_object_between_indexed_objects() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("UnindexedBetween.pdf");

        let mut content = b"q 0 0 1 rg 72 700 100 40 re f Q\n".to_vec();
        content.extend(std::iter::repeat_n(b' ', 16 * 1024));

        let mut original = Vec::new();
        original.extend_from_slice(b"%PDF-1.4\n");

        let off1 = original.len();
        original.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

        // Unindexed object 5 physically between indexed objects 1 and 2.
        original.extend_from_slice(b"5 0 obj\n(orphan payload)\nendobj\n");

        let off2 = original.len();
        original.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");

        let off3 = original.len();
        original.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>\nendobj\n",
        );

        let off4 = original.len();
        original.extend_from_slice(
            format!("4 0 obj\n<< /Length {} >>\nstream\n", content.len()).as_bytes(),
        );
        original.extend_from_slice(&content);
        original.extend_from_slice(b"\nendstream\nendobj\n");

        let xref_off = original.len();
        original.extend_from_slice(
            format!(
                "xref\n0 5\n0000000000 65535 f \n{off1:010} 00000 n \n{off2:010} 00000 n \n{off3:010} 00000 n \n{off4:010} 00000 n \ntrailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n"
            )
            .as_bytes(),
        );

        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let err = save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false))
            .unwrap_err();
        assert!(
            matches!(err, CompressError::DamagedStructure(_)),
            "expected DamagedStructure for unindexed object between indexed ones, got {err:?}"
        );
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);
    }

    #[test]
    fn refuses_junk_text_in_gap_between_objects() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("JunkGap.pdf");

        let mut content = b"q 0 0 1 rg 72 700 100 40 re f Q\n".to_vec();
        content.extend(std::iter::repeat_n(b' ', 16 * 1024));

        let mut original = Vec::new();
        original.extend_from_slice(b"%PDF-1.4\n");

        let off1 = original.len();
        original.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

        // Stray non-comment junk text in the gap between objects 1 and 2.
        original.extend_from_slice(b"stray junk bytes\n");

        let off2 = original.len();
        original.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");

        let off3 = original.len();
        original.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>\nendobj\n",
        );

        let off4 = original.len();
        original.extend_from_slice(
            format!("4 0 obj\n<< /Length {} >>\nstream\n", content.len()).as_bytes(),
        );
        original.extend_from_slice(&content);
        original.extend_from_slice(b"\nendstream\nendobj\n");

        let xref_off = original.len();
        original.extend_from_slice(
            format!(
                "xref\n0 5\n0000000000 65535 f \n{off1:010} 00000 n \n{off2:010} 00000 n \n{off3:010} 00000 n \n{off4:010} 00000 n \ntrailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n"
            )
            .as_bytes(),
        );

        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let err = save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false))
            .unwrap_err();
        assert!(
            matches!(err, CompressError::DamagedStructure(_)),
            "expected DamagedStructure for junk text in gap, got {err:?}"
        );
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);
    }

    #[test]
    fn refuses_missing_endobj_swallowing_unindexed_object() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("MissingEndobj.pdf");

        // r6 case (a): catalog 1 omits `endobj`, followed immediately by an unindexed
        // `5 0 obj (hidden payload) endobj`, so span 1 swallows object 5 unless the
        // global masked 1:1 header/endobj check catches the extra `5 0 obj`.
        let mut content = b"q 0 0 1 rg 72 700 100 40 re f Q\n".to_vec();
        content.extend(std::iter::repeat_n(b' ', 16 * 1024));

        let mut original = Vec::new();
        original.extend_from_slice(b"%PDF-1.4\n");

        let off1 = original.len();
        original.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\n");
        original.extend_from_slice(b"5 0 obj\n(hidden user data)\nendobj\n");

        let off2 = original.len();
        original.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");

        let off3 = original.len();
        original.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>\nendobj\n",
        );

        let off4 = original.len();
        original.extend_from_slice(
            format!("4 0 obj\n<< /Length {} >>\nstream\n", content.len()).as_bytes(),
        );
        original.extend_from_slice(&content);
        original.extend_from_slice(b"\nendstream\nendobj\n");

        let xref_off = original.len();
        original.extend_from_slice(
            format!(
                "xref\n0 5\n0000000000 65535 f \n{off1:010} 00000 n \n{off2:010} 00000 n \n{off3:010} 00000 n \n{off4:010} 00000 n \ntrailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n"
            )
            .as_bytes(),
        );

        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let err = save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false))
            .unwrap_err();
        assert!(
            matches!(err, CompressError::DamagedStructure(_)),
            "expected DamagedStructure for missing endobj swallowing object 5, got {err:?}"
        );
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);
    }

    #[test]
    fn refuses_unindexed_object_between_trailer_and_startxref() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("TailObject.pdf");

        // r6 case (b): an unindexed object placed between `trailer << ... >>` and
        // `startxref` (after the `xref` section) must be refused by the global
        // masked 0..EOF header/endobj check.
        let mut content = b"q 0 0 1 rg 72 700 100 40 re f Q\n".to_vec();
        content.extend(std::iter::repeat_n(b' ', 16 * 1024));

        let mut original = Vec::new();
        original.extend_from_slice(b"%PDF-1.4\n");

        let off1 = original.len();
        original.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

        let off2 = original.len();
        original.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");

        let off3 = original.len();
        original.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>\nendobj\n",
        );

        let off4 = original.len();
        original.extend_from_slice(
            format!("4 0 obj\n<< /Length {} >>\nstream\n", content.len()).as_bytes(),
        );
        original.extend_from_slice(&content);
        original.extend_from_slice(b"\nendstream\nendobj\n");

        let xref_off = original.len();
        original.extend_from_slice(
            format!(
                "xref\n0 5\n0000000000 65535 f \n{off1:010} 00000 n \n{off2:010} 00000 n \n{off3:010} 00000 n \n{off4:010} 00000 n \ntrailer\n<< /Size 5 /Root 1 0 R >>\n5 0 obj\n(tail user data)\nendobj\nstartxref\n{xref_off}\n%%EOF\n"
            )
            .as_bytes(),
        );

        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let err = save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false))
            .unwrap_err();
        assert!(
            matches!(err, CompressError::DamagedStructure(_)),
            "expected DamagedStructure for object between trailer and startxref, got {err:?}"
        );
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);
    }

    #[test]
    fn accepts_valid_pdf_with_comments_between_objects() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("WithComments.pdf");

        let mut content = b"q 0 0 1 rg 72 700 100 40 re f Q\n".to_vec();
        content.extend(std::iter::repeat_n(b' ', 16 * 1024));

        let mut original = Vec::new();
        original.extend_from_slice(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n% header comment\n");

        let off1 = original.len();
        original.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        original.extend_from_slice(b"% comment between object 1 and object 2\n");

        let off2 = original.len();
        original.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
        original.extend_from_slice(b"  % indented comment\n");

        let off3 = original.len();
        original.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>\nendobj\n",
        );

        let off4 = original.len();
        original.extend_from_slice(
            format!("4 0 obj\n<< /Length {} >>\nstream\n", content.len()).as_bytes(),
        );
        original.extend_from_slice(&content);
        original.extend_from_slice(b"\nendstream\nendobj\n% comment before xref\n");

        let xref_off = original.len();
        original.extend_from_slice(
            format!(
                "xref\n0 5\n0000000000 65535 f \n{off1:010} 00000 n \n{off2:010} 00000 n \n{off3:010} 00000 n \n{off4:010} 00000 n \ntrailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n"
            )
            .as_bytes(),
        );

        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let outcome =
            save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false)).unwrap();
        let CompressOutcome::Compressed {
            published,
            original_bytes,
            compressed_bytes,
        } = outcome
        else {
            panic!("expected Compressed outcome for valid PDF with comments, got {outcome:?}");
        };
        assert!(compressed_bytes < original_bytes);
        assert_eq!(published.pages, 1);
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);
    }

    #[test]
    fn refuses_incremental_update_with_revision_history() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("Incremental.pdf");
        let base = build_two_page_pdf(false, false);

        // Append a valid incremental revision with /Prev and a second %%EOF.
        let prev_xref = parse_last_startxref(&base).unwrap();
        let parsed = Document::load_mem(&base).unwrap();
        let root_ref = parsed.trailer.get(b"Root").unwrap().as_reference().unwrap();
        let size = parsed.trailer.get(b"Size").unwrap().as_i64().unwrap();
        let mut original = base;
        let new_xref_offset = original.len();
        let update = format!(
            "\nxref\n0 1\n0000000000 65535 f \ntrailer\n<< /Size {size} /Root {} {} R /Prev {prev_xref} >>\nstartxref\n{new_xref_offset}\n%%EOF\n",
            root_ref.0, root_ref.1
        );
        original.extend_from_slice(update.as_bytes());

        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let err = save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false))
            .unwrap_err();
        assert!(
            matches!(err, CompressError::HasRevisionHistory),
            "expected HasRevisionHistory, got {err:?}"
        );
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);
    }

    #[test]
    fn refuses_prev_chain_even_when_earlier_eof_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("DamagedEofPrev.pdf");
        let base = build_two_page_pdf(false, false);

        // Damage/erase the earlier %%EOF marker before appending an incremental /Prev revision,
        // leaving only a single %%EOF in the whole file.
        let prev_xref = parse_last_startxref(&base).unwrap();
        let parsed = Document::load_mem(&base).unwrap();
        let root_ref = parsed.trailer.get(b"Root").unwrap().as_reference().unwrap();
        let size = parsed.trailer.get(b"Size").unwrap().as_i64().unwrap();
        let mut original = base;
        let eof_pos = original
            .windows(5)
            .rposition(|w| w == b"%%EOF")
            .expect("initial %%EOF");
        original[eof_pos..eof_pos + 5].copy_from_slice(b"%XXXX");
        let new_xref_offset = original.len();
        let update = format!(
            "\nxref\n0 1\n0000000000 65535 f \ntrailer\n<< /Size {size} /Root {} {} R /Prev {prev_xref} >>\nstartxref\n{new_xref_offset}\n%%EOF\n",
            root_ref.0, root_ref.1
        );
        original.extend_from_slice(update.as_bytes());
        assert_eq!(
            count_eof_markers(&original),
            1,
            "fixture must have only one %%EOF marker"
        );

        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let err = save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false))
            .unwrap_err();
        assert!(
            matches!(err, CompressError::HasRevisionHistory),
            "expected HasRevisionHistory, got {err:?}"
        );
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);
    }

    /// Uncompressed `/ToUnicode` CMap body, ending the way real CMaps do.
    const TO_UNICODE_CMAP: &[u8] = b"/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n1 begincodespacerange\n<00> <FF>\nendcodespacerange\n1 beginbfrange\n<20> <7E> <0020>\nendbfrange\nendcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n%%EndResource\n%%EOF\n";

    /// Objects 1..=7 of a one-page classic-xref PDF whose uncompressed streams
    /// carry standalone `%%EOF`, `startxref` and `xref` lines: a `/ToUnicode`
    /// CMap (5) and an XMP-like metadata stream (7). `cmap_object` replaces
    /// object 5 when given.
    fn eof_in_stream_objects(cmap_object: Option<Vec<u8>>) -> Vec<Vec<u8>> {
        let mut content = b"BT /F1 24 Tf 72 700 Td (Hello CMap) Tj ET\n".to_vec();
        content.extend(std::iter::repeat_n(b' ', 16 * 1024));
        let mut metadata = b"<?xpacket begin=\"\"?>\n<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"/>\nxref\n0 1\n0000000000 65535 f \ntrailer\n<< /Size 1 >>\nstartxref\n9\n%%EOF\n".to_vec();
        metadata.extend(std::iter::repeat_n(b' ', 8 * 1024));
        metadata.extend_from_slice(b"\n<?xpacket end=\"w\"?>\n");
        let stream = |dict: &str, body: &[u8]| {
            let mut out = format!("<< {dict} /Length {} >>\nstream\n", body.len()).into_bytes();
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendstream");
            out
        };
        let cmap_object = cmap_object.unwrap_or_else(|| stream("", TO_UNICODE_CMAP));
        vec![
            b"<< /Type /Catalog /Pages 2 0 R /Metadata 7 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 6 0 R >> >> /Contents 4 0 R >>".to_vec(),
            stream("", &content),
            cmap_object,
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 5 0 R >>".to_vec(),
            stream("/Type /Metadata /Subtype /XML", &metadata),
        ]
    }

    /// One piece of a hand-laid-out PDF body.
    enum Part {
        /// Object `n 0 obj` with this body; `false` omits its `endobj`.
        Obj(u32, Vec<u8>, bool),
        /// Bytes written as-is (comments, stale revision data).
        Raw(Vec<u8>),
    }

    /// Lay out `parts` after a PDF header and close the file with one classic
    /// xref section for objects 1..=n. Returns the file and the offset of every
    /// object (index 0 = object 1).
    fn layout_pdf(parts: &[Part]) -> (Vec<u8>, Vec<usize>) {
        let mut out = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
        let mut offsets = vec![0usize; parts.iter().filter(|p| matches!(p, Part::Obj(..))).count()];
        for part in parts {
            match part {
                Part::Obj(n, body, terminated) => {
                    offsets[*n as usize - 1] = out.len();
                    out.extend_from_slice(format!("{n} 0 obj\n").as_bytes());
                    out.extend_from_slice(body);
                    out.extend_from_slice(if *terminated { b"\nendobj\n" } else { b"\n" });
                }
                Part::Raw(bytes) => out.extend_from_slice(bytes),
            }
        }
        append_xref_section(&mut out, &offsets, "");
        (out, offsets)
    }

    fn classic_xref_pdf(objects: Vec<Vec<u8>>) -> (Vec<u8>, Vec<usize>) {
        let parts: Vec<Part> = objects
            .into_iter()
            .zip(1u32..)
            .map(|(body, n)| Part::Obj(n, body, true))
            .collect();
        layout_pdf(&parts)
    }

    fn append_xref_section(out: &mut Vec<u8>, offsets: &[usize], extra_trailer: &str) {
        let xref_off = out.len();
        let mut tail = format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1);
        for off in offsets {
            tail.push_str(&format!("{off:010} 00000 n \n"));
        }
        tail.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R{extra_trailer} >>\nstartxref\n{xref_off}\n%%EOF\n",
            offsets.len() + 1
        ));
        out.extend_from_slice(tail.as_bytes());
    }

    const UPDATED_CATALOG: &[u8] = b"<< /Type /Catalog /Pages 2 0 R /Metadata 7 0 R /Lang (en) >>";

    /// Append a second revision that rewrites the catalog (object 1) and ends
    /// with a complete xref section for every object.
    fn append_catalog_revision(original: &mut Vec<u8>, offsets: &[usize], extra_trailer: &str) {
        let mut offsets = offsets.to_vec();
        offsets[0] = original.len();
        original.extend_from_slice(b"1 0 obj\n");
        original.extend_from_slice(UPDATED_CATALOG);
        original.extend_from_slice(b"\nendobj\n");
        append_xref_section(original, &offsets, extra_trailer);
    }

    fn assert_refused_untouched(
        parent: &Path,
        name: &str,
        original: &[u8],
        expect: fn(&CompressError) -> bool,
    ) {
        let source = parent.join(name);
        std::fs::write(&source, original).unwrap();
        let err = save_compressed_copy_with_cancel(&source, original, &AtomicBool::new(false))
            .unwrap_err();
        assert!(expect(&err), "{name}: unexpected error {err:?}");
        let siblings: Vec<_> = std::fs::read_dir(parent)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|file| file.to_string_lossy().contains("compressed"))
            .collect();
        assert!(siblings.is_empty(), "{name}: wrote {siblings:?}");
        assert_eq!(std::fs::read(&source).unwrap(), original);
    }

    fn is_revision_history(error: &CompressError) -> bool {
        matches!(error, CompressError::HasRevisionHistory)
    }

    fn strict_load(bytes: &[u8]) -> lopdf::Result<Document> {
        Document::load_mem_with_options(
            bytes,
            LoadOptions {
                strict: true,
                ..Default::default()
            },
        )
    }

    #[test]
    fn compresses_single_revision_with_revision_keywords_inside_streams() {
        // #3903: a single-revision classic-xref PDF whose uncompressed CMap and
        // metadata streams contain standalone `%%EOF`, `startxref` and `xref`
        // lines was refused as having revision history.
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("CMap.pdf");
        let (original, _) = classic_xref_pdf(eof_in_stream_objects(None));
        assert_eq!(count_eof_markers(&original), 3);
        assert_eq!(count_keyword_lines(&original, b"startxref"), 2);
        assert_eq!(count_keyword_lines(&original, b"xref"), 2);
        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let outcome =
            save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false)).unwrap();
        let CompressOutcome::Compressed {
            published,
            original_bytes,
            compressed_bytes,
        } = outcome
        else {
            panic!("expected Compressed outcome, got {outcome:?}");
        };
        assert_eq!(original_bytes, original.len() as u64);
        assert!(compressed_bytes < original_bytes);
        assert_eq!(published.pages, 1);
        assert_eq!(
            published.path.file_name().unwrap().to_str().unwrap(),
            "CMap (compressed).pdf"
        );
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);

        let compressed = std::fs::read(&published.path).unwrap();
        assert_eq!(compressed.len() as u64, compressed_bytes);
        let reopened = PdfDocument::open(compressed.clone(), None).unwrap();
        assert_eq!(reopened.sizes().len(), 1);
        assert_eq!(reopened.page_text(0).unwrap().trim(), "Hello CMap");
        let strict = strict_load(&compressed).unwrap();
        assert_eq!(strict.get_pages().len(), 1);
        let cmap = strict.get_object((5, 0)).unwrap().as_stream().unwrap();
        assert!(cmap.is_compressed());
        assert_eq!(cmap.decompressed_content().unwrap(), TO_UNICODE_CMAP);
    }

    #[test]
    fn refuses_incremental_update_when_streams_also_contain_eof() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let (base, offsets) = classic_xref_pdf(eof_in_stream_objects(None));
        let prev = parse_last_startxref(&base).unwrap();

        // A genuine incremental update chained with /Prev.
        let mut with_prev = base.clone();
        append_catalog_revision(&mut with_prev, &offsets, &format!(" /Prev {prev}"));
        assert_refused_untouched(&parent, "Prev.pdf", &with_prev, is_revision_history);

        // The same update with its /Prev link dropped: the new xref is complete
        // and strict lopdf loads it, but the first revision's catalog, xref,
        // trailer and `%%EOF` are still in the file.
        let mut without_prev = base;
        append_catalog_revision(&mut without_prev, &offsets, "");
        assert!(strict_load(&without_prev).is_ok());
        assert_refused_untouched(&parent, "NoPrev.pdf", &without_prev, is_revision_history);
    }

    #[test]
    fn refuses_two_revisions_whose_only_extra_eof_is_inside_a_stream() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();

        // Two revisions without /Prev and the first revision's `%%EOF` erased:
        // the other `%%EOF` lines are inside streams, so the masked view counts
        // only the final one. Byte coverage must still see the first revision.
        let (mut original, offsets) = classic_xref_pdf(eof_in_stream_objects(None));
        let eof = original.windows(5).rposition(|w| w == b"%%EOF").unwrap();
        original[eof..eof + 5].copy_from_slice(b"%XXXX");
        append_catalog_revision(&mut original, &offsets, "");
        assert!(strict_load(&original).is_ok());
        assert_eq!(count_eof_markers(&original), 3);
        assert_refused_untouched(&parent, "HiddenEof.pdf", &original, is_revision_history);

        // Every byte indexed and valid, but an earlier revision's `%%EOF`
        // survives as a comment between objects: the mask leaves comments
        // visible, so the masked count still refuses it.
        let objects = eof_in_stream_objects(None);
        let mut parts: Vec<Part> = objects
            .into_iter()
            .zip(1u32..)
            .skip(1)
            .map(|(body, n)| Part::Obj(n, body, true))
            .collect();
        parts.push(Part::Raw(b"%%EOF\n".to_vec()));
        parts.push(Part::Obj(1, UPDATED_CATALOG.to_vec(), true));
        let (original, _) = layout_pdf(&parts);
        let masked = strict_load_and_cover(&original).unwrap().1;
        assert_eq!(count_eof_markers(&masked), 2);
        assert_refused_untouched(&parent, "CommentEof.pdf", &original, is_revision_history);
    }

    #[test]
    fn unterminated_stream_cannot_mask_a_real_trailer() {
        // Object 5's data runs over a complete earlier xref/trailer/`%%EOF`
        // tail without a valid `endstream` at `/Length`. The mask is built only
        // from validated stream spans, so these files must fail closed.
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let old_tail: &[u8] =
            b"xref\n0 1\n0000000000 65535 f \ntrailer\n<< /Size 8 /Root 1 0 R >>\nstartxref\n9\n%%EOF\n";
        let mut body = TO_UNICODE_CMAP.to_vec();
        body.extend_from_slice(old_tail);

        // (1) No `endstream`/`endobj` after the data.
        let mut open_stream = format!("<< /Length {} >>\nstream\n", body.len()).into_bytes();
        open_stream.extend_from_slice(&body);
        let parts: Vec<Part> = eof_in_stream_objects(Some(open_stream))
            .into_iter()
            .zip(1u32..)
            .map(|(body, n)| Part::Obj(n, body, n != 5))
            .collect();
        let (original, _) = layout_pdf(&parts);
        assert!(strict_load_and_cover(&original).is_err());
        assert_refused_untouched(
            &parent,
            "MissingEndstream.pdf",
            &original,
            is_revision_history,
        );

        // (2) `/Length` claims data far past the real xref section.
        let mut long_length = format!("<< /Length {} >>\nstream\n", 1 << 20).into_bytes();
        long_length.extend_from_slice(&body);
        long_length.extend_from_slice(b"endstream");
        let (original, _) = classic_xref_pdf(eof_in_stream_objects(Some(long_length)));
        assert!(strict_load_and_cover(&original).is_err());
        assert_refused_untouched(&parent, "LongLength.pdf", &original, is_revision_history);
    }

    #[test]
    fn verify_object_graph_rejects_mutated_trailer_with_identical_objects() {
        let mut doc = Document::load_mem(&build_two_page_pdf(false, false)).unwrap();
        let info_id = doc.add_object(dictionary! {
            "Title" => Object::string_literal("Original Title"),
        });
        doc.trailer.set("Info", info_id);
        doc.trailer.set(
            "ID",
            Object::Array(vec![
                Object::String(b"aaaa".to_vec(), lopdf::StringFormat::Hexadecimal),
                Object::String(b"bbbb".to_vec(), lopdf::StringFormat::Hexadecimal),
            ]),
        );

        let reachable = collect_reachable_objects(&doc).unwrap();
        let baseline = build_object_graph_baseline(
            &doc,
            reachable,
            &BTreeSet::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        assert!(verify_object_graph_baseline(&doc, &baseline).is_ok());

        // Mutate a direct trailer value (/ID) while every indirect object stays byte-identical.
        let mut mutated_id = doc.clone();
        mutated_id.trailer.set(
            "ID",
            Object::Array(vec![
                Object::String(b"aaaa".to_vec(), lopdf::StringFormat::Hexadecimal),
                Object::String(b"cccc".to_vec(), lopdf::StringFormat::Hexadecimal),
            ]),
        );
        assert!(
            verify_object_graph_baseline(&mutated_id, &baseline).is_err(),
            "changed /ID trailer value must be refused"
        );

        // Reassign a trailer edge (/Info -> Root) while leaving the exact same IDs reachable
        // and every indirect object byte-identical.
        let mut mutated_edge = doc.clone();
        let root_ref = mutated_edge.trailer.get(b"Root").unwrap().clone();
        mutated_edge.trailer.set("Info", root_ref);
        assert!(
            verify_object_graph_baseline(&mutated_edge, &baseline).is_err(),
            "reassigned trailer edge must be refused"
        );
    }

    #[test]
    fn refuses_oversized_pdf_before_allocating() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("Huge.pdf");
        let original = build_two_page_pdf(false, false);
        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let err = save_compressed_copy_with_limit(
            &source,
            &original,
            (original.len() as u64) - 1,
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(
            matches!(err, CompressError::TooLarge { .. }),
            "expected TooLarge, got {err:?}"
        );
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);
    }

    #[test]
    fn allows_unencrypted_pdf_with_encrypt_string_in_title() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("TitleWithEncrypt.pdf");
        let mut doc = Document::load_mem(&build_two_page_pdf(false, false)).unwrap();
        let info_id = doc.add_object(dictionary! {
            "Title" => Object::string_literal("Notes on /Encrypt in PDF"),
        });
        doc.trailer.set("Info", info_id);
        let mut original = Vec::new();
        doc.save_to(&mut original).unwrap();
        assert!(
            original.windows(8).any(|w| w == b"/Encrypt"),
            "fixture must contain literal /Encrypt bytes in title"
        );
        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let outcome =
            save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false)).unwrap();
        let CompressOutcome::Compressed { published, .. } = outcome else {
            panic!("expected Compressed outcome, got {outcome:?}");
        };
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);
        let reopened = Document::load_mem(&std::fs::read(&published.path).unwrap()).unwrap();
        let title = reopened
            .get_object(info_id)
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"Title")
            .unwrap();
        assert_eq!(
            lopdf::decode_text_string(title).unwrap(),
            "Notes on /Encrypt in PDF"
        );
    }

    #[test]
    fn already_optimized_pdf_reports_no_savings_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("Optimal.pdf");
        let original = build_two_page_pdf(true, false);
        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let outcome =
            save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false)).unwrap();
        assert!(
            matches!(
                outcome,
                CompressOutcome::NoSavings {
                    original_bytes,
                    candidate_bytes
                } if original_bytes == original.len() as u64 && candidate_bytes >= original_bytes
            ),
            "expected NoSavings, got {outcome:?}"
        );
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);
    }

    #[test]
    fn refuses_signed_pdf_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("Signed.pdf");
        let mut doc = Document::load_mem(&build_two_page_pdf(false, false)).unwrap();
        let sig_id = doc.add_object(dictionary! {
            "Type" => "Sig",
            "ByteRange" => vec![0.into(), 1.into(), 2.into(), 3.into()],
            "Contents" => Object::string_literal("synthetic"),
        });
        let catalog_id = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
        doc.get_object_mut(catalog_id)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Perms", dictionary! { "DocMDP" => sig_id });
        let mut original = Vec::new();
        doc.save_to(&mut original).unwrap();
        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let err = save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false))
            .unwrap_err();
        assert!(matches!(err, CompressError::Signed), "got {err:?}");
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);
    }

    #[test]
    fn refuses_encrypted_pdf_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("Locked.pdf");
        let mut doc = Document::load_mem(&build_two_page_pdf(false, false)).unwrap();
        let file_id = vec![Object::String(
            b"0123456789abcdef".to_vec(),
            lopdf::StringFormat::Hexadecimal,
        )];
        doc.trailer.set("ID", Object::Array(file_id.clone()));
        let version = lopdf::EncryptionVersion::V2 {
            document: &doc,
            owner_password: "owner",
            user_password: "user",
            key_length: 128,
            permissions: lopdf::Permissions::PRINTABLE,
        };
        let state = lopdf::EncryptionState::try_from(version).unwrap();
        doc.encrypt(&state).unwrap();
        let mut original = Vec::new();
        doc.save_to(&mut original).unwrap();
        let original_sha = sha256_hex(&original);
        std::fs::write(&source, &original).unwrap();

        let err = save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false))
            .unwrap_err();
        assert!(matches!(err, CompressError::Encrypted), "got {err:?}");
        assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);
    }

    #[test]
    fn uses_numeric_collision_suffix_when_sibling_exists() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let source = parent.join("Report.pdf");
        let existing = parent.join("Report (compressed).pdf");
        let original = build_two_page_pdf(false, false);
        let original_sha = sha256_hex(&original);
        let existing_bytes = b"keep me untouched";
        let existing_sha = sha256_hex(existing_bytes);
        std::fs::write(&source, &original).unwrap();
        std::fs::write(&existing, existing_bytes).unwrap();

        let outcome =
            save_compressed_copy_with_cancel(&source, &original, &AtomicBool::new(false)).unwrap();
        let CompressOutcome::Compressed { published, .. } = outcome else {
            panic!("expected Compressed outcome, got {outcome:?}");
        };
        assert_eq!(
            published.path.file_name().unwrap().to_str().unwrap(),
            "Report (compressed) 2.pdf"
        );
        assert_eq!(sha256_hex(&std::fs::read(&source).unwrap()), original_sha);
        assert_eq!(sha256_hex(&std::fs::read(&existing).unwrap()), existing_sha);
    }
}
