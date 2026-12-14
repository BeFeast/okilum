//! Lossless stream compression via `lopdf` (#3883, epic #3369).
//!
//! Compresses uncompressed streams with FlateDecode while preserving document
//! structure, refusing signed or encrypted PDFs, and publishing a verified
//! sibling copy only when the result is strictly smaller than the source.

use crate::output::{check_cancel, verification_ink};
use crate::{
    scan_signatures, write_output, OpenError, OutputCheck, OutputError, OutputTarget, PdfDocument,
    PublishedOutput, SignatureScan,
};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug)]
pub enum CompressError {
    Cancelled,
    Encrypted,
    Signed,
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
/// The source file is never modified. Encrypted and signed PDFs are refused.
pub fn save_compressed_copy_with_cancel(
    source_path: &Path,
    bytes: &[u8],
    cancel: &AtomicBool,
) -> Result<CompressOutcome, CompressError> {
    if cancel.load(Ordering::Acquire) {
        return Err(CompressError::Cancelled);
    }

    // 1. Inspect with lopdf and refuse encrypted or unreadable PDFs.
    let mut lopdf_doc = match lopdf::Document::load_mem(bytes) {
        Ok(doc) => doc,
        Err(error) => {
            if matches!(
                PdfDocument::open(bytes.to_vec(), None),
                Err(OpenError::NeedsPassword)
            ) {
                return Err(CompressError::Encrypted);
            }
            return Err(CompressError::Unreadable(error.to_string()));
        }
    };
    if lopdf_doc.was_encrypted() || lopdf_doc.trailer.has(b"Encrypt") {
        return Err(CompressError::Encrypted);
    }

    // 2. Refuse signed PDFs (and fail closed if signature status is uncertain).
    match scan_signatures(bytes) {
        SignatureScan::Clean => {}
        SignatureScan::Signed(_) => return Err(CompressError::Signed),
        SignatureScan::Uncertain(reason) => {
            if reason.contains("encrypted") {
                return Err(CompressError::Encrypted);
            }
            return Err(CompressError::Unreadable(reason));
        }
    }

    if cancel.load(Ordering::Acquire) {
        return Err(CompressError::Cancelled);
    }

    // 3. Open with PDFium to confirm unencrypted status and capture verification baseline.
    let source = PdfDocument::open(bytes.to_vec(), None).map_err(|error| match error {
        OpenError::NeedsPassword => CompressError::Encrypted,
        other => CompressError::Open(other),
    })?;
    if source.encryption().is_some() {
        return Err(CompressError::Encrypted);
    }

    // 4. Losslessly compress uncompressed streams using FlateDecode, keeping any
    //    stream unchanged if compression does not make it smaller.
    let mut streams_compressed = 0usize;
    for object in lopdf_doc.objects.values_mut() {
        if cancel.load(Ordering::Acquire) {
            return Err(CompressError::Cancelled);
        }
        if let lopdf::Object::Stream(stream) = object {
            let skip_special = matches!(
                stream.dict.get(b"Type"),
                Ok(lopdf::Object::Name(name)) if name == b"XRef" || name == b"ObjStm"
            );
            if stream.allows_compression && !stream.is_compressed() && !skip_special {
                let original_len = stream.content.len();
                let original_dict = stream.dict.clone();
                let original_content = stream.content.clone();
                if stream.compress().is_ok() {
                    if stream.content.len() < original_len {
                        streams_compressed += 1;
                    } else {
                        stream.dict = original_dict;
                        stream.content = original_content;
                    }
                }
            }
        }
    }

    let original_bytes = bytes.len() as u64;
    if streams_compressed == 0 {
        return Ok(CompressOutcome::NoSavings {
            original_bytes,
            candidate_bytes: original_bytes,
        });
    }

    if cancel.load(Ordering::Acquire) {
        return Err(CompressError::Cancelled);
    }

    let mut proposed = Vec::with_capacity(bytes.len());
    lopdf_doc
        .save_to(&mut proposed)
        .map_err(|error| CompressError::SaveFailed(error.to_string()))?;

    let candidate_bytes = proposed.len() as u64;
    if candidate_bytes >= original_bytes {
        return Ok(CompressOutcome::NoSavings {
            original_bytes,
            candidate_bytes,
        });
    }

    // 5. Capture per-page baseline (sizes, text, render ink, outline) before staging.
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
            let reopened = lopdf::Document::load_mem(verified.bytes)
                .map_err(|error| format!("lopdf could not reopen compressed PDF: {error}"))?;
            if reopened.was_encrypted() || reopened.trailer.has(b"Encrypt") {
                return Err("compressed PDF unexpectedly carries encryption".into());
            }
            if reopened.get_pages().len() != expected_pages {
                return Err(format!(
                    "lopdf reads {} pages, expected {expected_pages}",
                    reopened.get_pages().len()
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

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{dictionary, Document, Object, Stream};

    /// Pure-Rust SHA-256 (FIPS 180-4) for test assertions without extra dependencies.
    fn sha256_hex(data: &[u8]) -> String {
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
        h.iter().map(|word| format!("{word:08x}")).collect()
    }

    fn build_two_page_pdf(compress_streams: bool, with_outline: bool) -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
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
