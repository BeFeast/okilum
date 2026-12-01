//! Page operations (#3373): order (per-page text), `/Rotate`, counts, kept
//! structure, the independent-reader check, progress/cancel, and publishing
//! through the safe output writer.
// One-range `Split::Ranges` lists are intended here.
#![allow(clippy::single_range_in_vec_init)]

use crate::fixture;
use crate::*;
use ::core::prelude::v1::test;
use lopdf::{Document, Object};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

fn none() -> OpControl<'static> {
    OpControl::new()
}

/// `n` coloured pages labelled "Page 1" … "Page n" (the S0 generator).
fn plain(n: usize, tint: f32) -> Vec<u8> {
    let pages: Vec<_> = (0..n)
        .map(|index| (300., 200., [tint, 1. - (index % 7) as f32 / 10., 0.9]))
        .collect();
    fixture::pdf(&pages)
}

/// Per-page text and `/Rotate` as PDFium reads the written bytes back.
fn pdfium_pages(bytes: &[u8]) -> Vec<(String, u16)> {
    let document = PdfDocument::open(bytes.to_vec(), None).unwrap();
    (0..document.sizes().len())
        .map(|index| {
            (
                document.page_text(index).unwrap().trim().to_string(),
                document.page_rotation(index).unwrap(),
            )
        })
        .collect()
}

fn texts(bytes: &[u8]) -> Vec<String> {
    pdfium_pages(bytes)
        .into_iter()
        .map(|(text, _)| text)
        .collect()
}

/// `/Rotate` of every page as lopdf, an independent parser, reads it
/// (inherited values included; absent means 0).
fn lopdf_rotations(bytes: &[u8]) -> Vec<i64> {
    let document = Document::load_mem(bytes).unwrap();
    document
        .get_pages()
        .values()
        .map(|&id| {
            let mut dict = document.get_dictionary(id).unwrap();
            loop {
                if let Ok(rotate) = dict.get(b"Rotate").and_then(Object::as_i64) {
                    break rotate.rem_euclid(360);
                }
                match dict.get(b"Parent").and_then(Object::as_reference) {
                    Ok(parent) => dict = document.get_dictionary(parent).unwrap(),
                    Err(_) => break 0,
                }
            }
        })
        .collect()
}

fn catalog_has(bytes: &[u8], key: &[u8]) -> bool {
    Document::load_mem(bytes)
        .unwrap()
        .catalog()
        .is_ok_and(|catalog| catalog.has(key))
}

fn labels(range: std::ops::RangeInclusive<usize>) -> Vec<String> {
    range.map(|n| format!("Page {n}")).collect()
}

#[test]
fn merge_keeps_page_order_rotation_and_reports_dropped_structure() {
    let merged = merge(vec![fixture::structure(), plain(2, 0.2)], &mut none()).unwrap();
    assert_eq!(merged.page_count(), 6);
    let mut want = labels(1..=4);
    want.extend(labels(1..=2));
    let read = pdfium_pages(&merged.bytes);
    // Page 1 of the structure fixture also carries its two link captions.
    assert!(read[0].0.starts_with("Page 1"), "{read:?}");
    assert_eq!(
        read.iter()
            .skip(1)
            .map(|(t, _)| t.clone())
            .collect::<Vec<_>>(),
        want[1..]
    );
    assert_eq!(
        read.iter().map(|&(_, r)| r).collect::<Vec<_>>(),
        [0, 0, 90, 270, 0, 0]
    );
    assert_eq!(lopdf_rotations(&merged.bytes), [0, 0, 90, 270, 0, 0]);
    // What merge keeps, per the S1 spike: pages, annotations and links, but
    // neither the outlines nor the AcroForm. The output says so.
    assert_eq!(
        merged.dropped,
        Dropped {
            outlines: true,
            form: true
        }
    );
    assert!(!catalog_has(&merged.bytes, b"Outlines"));
    assert!(!catalog_has(&merged.bytes, b"AcroForm"));
    let readback = fixture::assert_readable_everywhere(&merged.bytes);
    assert_eq!(readback.pages, 6);
    // The expectation matches what was written.
    let reopened = PdfDocument::open(merged.bytes.clone(), None).unwrap();
    verify_pages(&reopened, &merged.pages).unwrap();

    // Control: plain sources have nothing to drop.
    let plain_merge = merge(vec![plain(1, 0.1), plain(1, 0.5)], &mut none()).unwrap();
    assert_eq!(plain_merge.dropped, Dropped::default());
    assert_eq!(texts(&plain_merge.bytes), ["Page 1", "Page 1"]);
}

#[test]
fn extract_and_split_produce_the_selected_pages() {
    let source = fixture::structure();
    let extracted = extract(source.clone(), &[2, 1], &mut none()).unwrap();
    assert_eq!(texts(&extracted.bytes), ["Page 3", "Page 2"]);
    assert_eq!(lopdf_rotations(&extracted.bytes), [90, 0]);
    fixture::assert_readable_everywhere(&extracted.bytes);

    let parts = split(
        source.clone(),
        &Split::Ranges(vec![1..2, 2..4]),
        &mut none(),
    )
    .unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(texts(&parts[0].bytes), ["Page 2"]);
    assert_eq!(texts(&parts[1].bytes), ["Page 3", "Page 4"]);
    assert_eq!(lopdf_rotations(&parts[1].bytes), [90, 270]);

    let every = split(
        plain(7, 0.3),
        &Split::Every(NonZeroUsize::new(3).unwrap()),
        &mut none(),
    )
    .unwrap();
    let counts: Vec<_> = every.iter().map(PageOpOutput::page_count).collect();
    assert_eq!(counts, [3, 3, 1]);
    assert_eq!(texts(&every[2].bytes), ["Page 7"]);
    for part in parts.iter().chain(&every) {
        fixture::assert_readable_everywhere(&part.bytes);
    }

    assert_eq!(
        extract(source.clone(), &[], &mut none()).err(),
        Some(PageOpError::EmptySelection)
    );
    assert_eq!(
        extract(source.clone(), &[1, 1], &mut none()).err(),
        Some(PageOpError::DuplicatePage { page: 1 })
    );
    assert_eq!(
        split(source.clone(), &Split::Ranges(vec![2..5]), &mut none()).err(),
        Some(PageOpError::PageOutOfRange {
            source: 0,
            page: 4,
            pages: 4
        })
    );
    assert_eq!(
        split(source, &Split::Ranges(vec![2..2]), &mut none()).err(),
        Some(PageOpError::EmptySelection)
    );
}

#[test]
fn reorder_moves_pages_in_place_and_keeps_outlines_and_form() {
    let source = fixture::structure();
    let reordered = reorder(source.clone(), &[3, 1, 0, 2], &mut none()).unwrap();
    let read = pdfium_pages(&reordered.bytes);
    assert_eq!(read[0].0, "Page 4");
    assert_eq!(read[1].0, "Page 2");
    assert!(read[2].0.starts_with("Page 1"));
    assert_eq!(read[3].0, "Page 3");
    assert_eq!(lopdf_rotations(&reordered.bytes), [270, 0, 0, 90]);
    assert_eq!(reordered.dropped, Dropped::default());
    assert!(catalog_has(&reordered.bytes, b"Outlines"));
    assert!(catalog_has(&reordered.bytes, b"AcroForm"));
    fixture::assert_readable_everywhere(&reordered.bytes);

    assert_eq!(
        reorder(source.clone(), &[0, 1, 2], &mut none()).err(),
        Some(PageOpError::NotAPermutation { pages: 4, given: 3 })
    );
    assert_eq!(
        reorder(source.clone(), &[0, 1, 2, 2], &mut none()).err(),
        Some(PageOpError::DuplicatePage { page: 2 })
    );
    assert_eq!(
        reorder(source, &[0, 1, 2, 4], &mut none()).err(),
        Some(PageOpError::PageOutOfRange {
            source: 0,
            page: 4,
            pages: 4
        })
    );
}

#[test]
fn rotate_adds_to_the_current_rotate_of_selected_pages_only() {
    let source = fixture::structure();
    assert_eq!(lopdf_rotations(&source), [0, 0, 90, 270]);
    let turned = rotate(
        source.clone(),
        &[0, 2, 3],
        Rotation::Clockwise90,
        &mut none(),
    )
    .unwrap();
    assert_eq!(lopdf_rotations(&turned.bytes), [90, 0, 180, 0]);
    assert_eq!(
        pdfium_pages(&turned.bytes)
            .iter()
            .map(|&(_, r)| r)
            .collect::<Vec<_>>(),
        [90, 0, 180, 0]
    );
    assert_eq!(texts(&turned.bytes)[1..], labels(2..=4));
    assert!(catalog_has(&turned.bytes, b"Outlines"));
    fixture::assert_readable_everywhere(&turned.bytes);

    let back = rotate(
        turned.bytes.clone(),
        &[0],
        Rotation::CounterClockwise90,
        &mut none(),
    )
    .unwrap();
    assert_eq!(lopdf_rotations(&back.bytes), [0, 0, 180, 0]);
    let half = rotate(source.clone(), &[1], Rotation::Rotate180, &mut none()).unwrap();
    assert_eq!(lopdf_rotations(&half.bytes), [0, 180, 90, 270]);

    assert_eq!(
        rotate(source.clone(), &[], Rotation::Clockwise90, &mut none()).err(),
        Some(PageOpError::EmptySelection)
    );
    assert_eq!(
        rotate(source, &[9], Rotation::Clockwise90, &mut none()).err(),
        Some(PageOpError::PageOutOfRange {
            source: 0,
            page: 9,
            pages: 4
        })
    );
}

#[test]
fn delete_removes_the_listed_pages_and_keeps_one_at_least() {
    let source = fixture::structure();
    let kept = delete(source.clone(), &[3, 1], &mut none()).unwrap();
    let read = pdfium_pages(&kept.bytes);
    assert_eq!(read.len(), 2);
    assert!(read[0].0.starts_with("Page 1"));
    assert_eq!(read[1], ("Page 3".to_string(), 90));
    assert_eq!(lopdf_rotations(&kept.bytes), [0, 90]);
    assert!(catalog_has(&kept.bytes, b"Outlines"));
    assert!(catalog_has(&kept.bytes, b"AcroForm"));
    fixture::assert_readable_everywhere(&kept.bytes);

    assert_eq!(
        delete(source.clone(), &[0, 1, 2, 3], &mut none()).err(),
        Some(PageOpError::WouldRemoveAllPages)
    );
    assert_eq!(
        delete(source.clone(), &[], &mut none()).err(),
        Some(PageOpError::EmptySelection)
    );
    assert_eq!(
        delete(source, &[4], &mut none()).err(),
        Some(PageOpError::PageOutOfRange {
            source: 0,
            page: 4,
            pages: 4
        })
    );
}

#[test]
fn encrypted_and_broken_sources_are_refused() {
    let files = crate::spikes::encrypted_matrix();
    let read = |variant| std::fs::read(files.path().join(format!("{variant}.pdf"))).unwrap();
    // User password: refused without opening.
    assert_eq!(
        merge(vec![plain(1, 0.1), read('a')], &mut none()).err(),
        Some(PageOpError::Encrypted { source: 1 })
    );
    // Owner-password-only: opens without a password, but a new document would
    // silently drop its restrictions.
    assert!(PdfDocument::open(read('b'), None).is_ok());
    assert_eq!(
        rotate(read('b'), &[0], Rotation::Clockwise90, &mut none()).err(),
        Some(PageOpError::Encrypted { source: 0 })
    );
    assert_eq!(
        merge(vec![b"not a pdf".to_vec()], &mut none()).err(),
        Some(PageOpError::Open {
            source: 0,
            error: OpenError::Unreadable
        })
    );
    assert_eq!(
        merge(Vec::new(), &mut none()).err(),
        Some(PageOpError::EmptySelection)
    );
}

#[test]
fn merging_300_pages_reports_progress_and_can_be_cancelled() {
    let first = plain(150, 0.1);
    let second = plain(150, 0.6);
    let mut events = Vec::new();
    let started = Instant::now();
    let merged = merge(
        vec![first.clone(), second.clone()],
        &mut OpControl::new().with_progress(|progress| events.push(progress)),
    )
    .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(merged.page_count(), 300);
    let chunks = 2 * 150usize.div_ceil(IMPORT_CHUNK_PAGES);
    assert_eq!(events.len(), 1 + chunks, "{events:?}");
    assert_eq!(
        events[0],
        Progress {
            done: 0,
            total: 300
        }
    );
    assert_eq!(
        events.last(),
        Some(&Progress {
            done: 300,
            total: 300
        })
    );
    assert!(events.windows(2).all(|pair| pair[0].done < pair[1].done));
    let read = texts(&merged.bytes);
    assert_eq!(read[0], "Page 1");
    assert_eq!(read[149], "Page 150");
    assert_eq!(read[150], "Page 1");
    assert_eq!(read[299], "Page 150");
    let readback = fixture::assert_readable_everywhere(&merged.bytes);
    assert_eq!(readback.pages, 300);
    eprintln!(
        "MERGE 300 pages: {elapsed:?}, inputs {} + {} bytes, output {} bytes, {} progress events",
        first.len(),
        second.len(),
        merged.bytes.len(),
        events.len()
    );

    // Cancel from the progress callback once 64 pages are in.
    let cancel = AtomicBool::new(false);
    let mut last = None;
    let result = merge(
        vec![first, second],
        &mut OpControl::new()
            .with_cancel(&cancel)
            .with_progress(|progress| {
                last = Some(progress);
                if progress.done >= 64 {
                    cancel.store(true, Ordering::Relaxed);
                }
            }),
    );
    assert_eq!(result.err(), Some(PageOpError::Cancelled));
    assert_eq!(
        last,
        Some(Progress {
            done: 64,
            total: 300
        })
    );

    // A flag set before the start stops before any engine work or progress.
    let cancelled = AtomicBool::new(true);
    let mut reported = 0;
    let result = rotate(
        plain(2, 0.4),
        &[0],
        Rotation::Clockwise90,
        &mut OpControl::new()
            .with_cancel(&cancelled)
            .with_progress(|_| reported += 1),
    );
    assert_eq!(result.err(), Some(PageOpError::Cancelled));
    assert_eq!(reported, 0);
}

#[test]
fn outputs_publish_through_the_safe_writer_and_a_wrong_expectation_writes_nothing() {
    let folder = tempfile::tempdir().unwrap();
    let source_path = folder.path().join("report.pdf");
    let source = fixture::structure();
    std::fs::write(&source_path, &source).unwrap();
    let other_path = folder.path().join("annex.pdf");
    std::fs::write(&other_path, plain(2, 0.5)).unwrap();

    let merged = merge(
        vec![source.clone(), std::fs::read(&other_path).unwrap()],
        &mut none(),
    )
    .unwrap();
    let target = OutputTarget::tagged_next_to(&source_path, "merged").unwrap();
    let published = merged.write(&source_path, &target, None).unwrap();
    assert_eq!(published.path, folder.path().join("report (merged).pdf"));
    assert_eq!(published.pages, 6);
    assert_eq!(std::fs::read(&published.path).unwrap(), merged.bytes);
    // The new-file default never overwrites: the next one gets a suffix.
    let again = merged.write(&source_path, &target, None).unwrap();
    assert_eq!(again.path, folder.path().join("report (merged) 2.pdf"));
    assert_eq!(
        std::fs::read(&source_path).unwrap(),
        source,
        "source untouched"
    );

    let first = extract(source.clone(), &[0, 1, 2], &mut none()).unwrap();
    let target = OutputTarget::tagged_next_to(&source_path, "pages 1-3").unwrap();
    let published = first.write(&source_path, &target, None).unwrap();
    assert_eq!(published.path, folder.path().join("report (pages 1-3).pdf"));

    // Negative control: the rotate expectation applied to the unrotated
    // source must fail verification and leave no file behind.
    let turned = rotate(source.clone(), &[1], Rotation::Clockwise90, &mut none()).unwrap();
    let before: Vec<_> = std::fs::read_dir(folder.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    let target = OutputTarget::tagged_next_to(&source_path, "rotated").unwrap();
    let error =
        write_output(&source_path, &target, None, &source, turned.output_check()).unwrap_err();
    assert!(
        matches!(&error, OutputError::VerificationFailed(reason) if reason.contains("page 2 has /Rotate 0, expected 90")),
        "{error}"
    );
    let after: Vec<_> = std::fs::read_dir(folder.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(before.len(), after.len(), "nothing published: {after:?}");
    // Text is checked too: page order swapped against the expectation fails.
    let swapped = reorder(source.clone(), &[1, 0, 2, 3], &mut none()).unwrap();
    let error = write_output(
        &source_path,
        &target,
        None,
        &swapped.bytes,
        unrotated(&turned).output_check(),
    )
    .unwrap_err();
    assert!(
        matches!(&error, OutputError::VerificationFailed(reason) if reason.contains("page 1 text differs")),
        "{error}"
    );

    // Replace in place: the verified rotation replaces the original and the
    // displaced original is kept as a backup.
    let published = turned
        .write(&source_path, &OutputTarget::Replace, Some(&source))
        .unwrap();
    assert_eq!(published.path, source_path);
    assert_eq!(
        lopdf_rotations(&std::fs::read(&source_path).unwrap()),
        [0, 90, 90, 270]
    );
    let backup = published.displaced_backup.expect("displaced backup");
    assert_eq!(std::fs::read(backup).unwrap(), source);
}

/// `output`'s expectation with the rotation of every page kept, so only the
/// per-page text decides.
fn unrotated(output: &PageOpOutput) -> PageOpOutput {
    PageOpOutput {
        bytes: Vec::new(),
        pages: output
            .pages
            .iter()
            .map(|page| ExpectedPage {
                text: page.text.clone(),
                rotation: 0,
            })
            .collect(),
        dropped: Dropped::default(),
    }
}
