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
            form: true,
            ..Dropped::default()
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

    // A flag set before the start stops before any progress is reported.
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
    let published = merged.write(&source_path, &target).unwrap();
    assert_eq!(published.path, folder.path().join("report (merged).pdf"));
    assert_eq!(published.pages, 6);
    assert_eq!(std::fs::read(&published.path).unwrap(), merged.bytes);
    // The new-file default never overwrites: the next one gets a suffix.
    let again = merged.write(&source_path, &target).unwrap();
    assert_eq!(again.path, folder.path().join("report (merged) 2.pdf"));
    assert_eq!(
        std::fs::read(&source_path).unwrap(),
        source,
        "source untouched"
    );

    let first = extract(source.clone(), &[0, 1, 2], &mut none()).unwrap();
    let target = OutputTarget::tagged_next_to(&source_path, "pages 1-3").unwrap();
    let published = first.write(&source_path, &target).unwrap();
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

    // The structure fixture has a form, so it is never replaced.
    let error = turned
        .write(&source_path, &OutputTarget::Replace)
        .unwrap_err();
    assert!(
        matches!(
            error,
            OutputError::ReplaceNotAllowed(ReplaceRefusal::MayBeSigned)
        ),
        "{error}"
    );
    assert_eq!(std::fs::read(&source_path).unwrap(), source);

    // Replace in place: a lossless edit of a file read from its path replaces
    // it, and the displaced original is kept as a backup.
    let plain_path = folder.path().join("plain.pdf");
    let plain_bytes = plain(3, 0.3);
    std::fs::write(&plain_path, &plain_bytes).unwrap();
    let file = SourceFile::read(&plain_path).unwrap();
    let turned = rotate(file, &[1], Rotation::Clockwise90, &mut none()).unwrap();
    assert_eq!(turned.replace_refusal(), None);
    let published = turned.write(&plain_path, &OutputTarget::Replace).unwrap();
    assert_eq!(published.path, plain_path);
    assert_eq!(
        lopdf_rotations(&std::fs::read(&plain_path).unwrap()),
        [0, 90, 0]
    );
    let backup = published.displaced_backup.expect("displaced backup");
    assert_eq!(std::fs::read(backup).unwrap(), plain_bytes);
    // The same result from bytes alone may not replace anything.
    let unbound = rotate(plain_bytes, &[1], Rotation::Clockwise90, &mut none()).unwrap();
    assert_eq!(
        unbound.replace_refusal(),
        Some(ReplaceRefusal::NotReadFromFile)
    );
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
                ink: page.ink,
            })
            .collect(),
        dropped: Dropped::default(),
        replace: Err(ReplaceRefusal::NotReadFromFile),
    }
}

// ---- r1 review regressions (#3406) ----

/// Two pages under two intermediate `/Pages` nodes A and B, plus `/Outlines`.
#[derive(Default, Clone, Copy)]
struct Branched {
    /// B carries page 2's `/Resources` (font and Form XObject `/Fm1`).
    inherit_resources: bool,
    /// The root carries other `/Resources` whose `/Fm1` fills a rectangle of
    /// the same size elsewhere, so a re-parented page 2 would show it.
    root_resources: bool,
    /// Page 2 has its own `/MediaBox [0 0 400 250]`; otherwise B carries it.
    own_media: bool,
    /// B carries `/CropBox [0 0 350 220]`.
    crop: bool,
    /// The catalog lists `report.csv` under `/Names /EmbeddedFiles`.
    attachment: bool,
}

/// Node B also carries `/Rotate -90`, which page 2 inherits.
fn branched(options: Branched) -> Vec<u8> {
    let mut w = fixture::Writer::new();
    let catalog = w.reserve();
    let root = w.reserve();
    let (a, b) = (w.reserve(), w.reserve());
    let (p1, p2) = (w.reserve(), w.reserve());
    let helv = w.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let form = w.stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 400 250]",
        b"0.2 0.4 0.8 rg 20 60 200 120 re f",
    );
    let resources = format!("<< /Font << /F1 {helv} 0 R >> /XObject << /Fm1 {form} 0 R >> >>");
    let c1 = w.stream("", b"BT /F1 24 Tf 0 0 0 rg 36 36 Td (Page 1) Tj ET");
    let c2 = w.stream(
        "",
        b"q /Fm1 Do Q BT /F1 24 Tf 0 0 0 rg 36 200 Td (Page 2) Tj ET",
    );
    w.set(
        p1,
        format!(
            "<< /Type /Page /Parent {a} 0 R /MediaBox [0 0 300 200] /Resources {resources} \
             /Contents {c1} 0 R >>"
        ),
    );
    let mut own = String::new();
    if !options.inherit_resources {
        own += &format!("/Resources {resources} ");
    }
    if options.own_media {
        own += "/MediaBox [0 0 400 250] ";
    }
    w.set(
        p2,
        format!("<< /Type /Page /Parent {b} 0 R {own} /Contents {c2} 0 R >>"),
    );
    w.set(
        a,
        format!("<< /Type /Pages /Parent {root} 0 R /Kids [{p1} 0 R] /Count 1 >>"),
    );
    let mut on_b = String::new();
    if options.inherit_resources {
        on_b += &format!("/Resources {resources} ");
    }
    if !options.own_media {
        on_b += "/MediaBox [0 0 400 250] ";
    }
    if options.crop {
        on_b += "/CropBox [0 0 350 220] ";
    }
    w.set(
        b,
        format!(
            "<< /Type /Pages /Parent {root} 0 R /Kids [{p2} 0 R] /Count 1 /Rotate -90 {on_b}>>"
        ),
    );
    let on_root = if options.root_resources {
        let other = w.stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 400 250]",
            b"0.8 0.2 0.2 rg 160 20 200 120 re f",
        );
        format!("/Resources << /Font << /F1 {helv} 0 R >> /XObject << /Fm1 {other} 0 R >> >>")
    } else {
        String::new()
    };
    w.set(
        root,
        format!(
            "<< /Type /Pages /Kids [{a} 0 R {b} 0 R] /Count 2 /MediaBox [0 0 300 200] {on_root} >>"
        ),
    );
    let outlines = w.reserve();
    let entry = w.add(format!(
        "<< /Title (Start) /Parent {outlines} 0 R /Dest [{p1} 0 R /Fit] >>"
    ));
    w.set(
        outlines,
        format!("<< /Type /Outlines /First {entry} 0 R /Last {entry} 0 R /Count 1 >>"),
    );
    let names = if options.attachment {
        let data = w.stream("/Type /EmbeddedFile", b"a,b\n1,2\n");
        let spec = w.add(format!(
            "<< /Type /Filespec /F (report.csv) /UF (report.csv) /EF << /F {data} 0 R >> >>"
        ));
        format!("/Names << /EmbeddedFiles << /Names [(report.csv) {spec} 0 R] >> >>")
    } else {
        String::new()
    };
    w.set(
        catalog,
        format!("<< /Type /Catalog /Pages {root} 0 R /Outlines {outlines} 0 R {names} >>"),
    );
    w.finish(catalog)
}

fn inherited(inherit_resources: bool) -> Vec<u8> {
    branched(Branched {
        inherit_resources,
        ..Branched::default()
    })
}

fn pdfium_ink(bytes: &[u8], index: usize) -> usize {
    let document = PdfDocument::open(bytes.to_vec(), None).unwrap();
    let bitmap = document.render(index, 200).unwrap();
    bitmap
        .bgra
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|pixel| pixel[..3].iter().any(|&c| c < 240))
        .count()
}

fn page_size(bytes: &[u8], index: usize) -> PageSize {
    PdfDocument::open(bytes.to_vec(), None).unwrap().sizes()[index]
}

/// Finding 1: a reorder keeps inherited `/Rotate`, page boxes and
/// `/Resources`; it never publishes a blank or unrotated page.
#[test]
fn reorder_keeps_inherited_rotation_boxes_and_resources() {
    for inherit_resources in [false, true] {
        let source = inherited(inherit_resources);
        assert_eq!(lopdf_rotations(&source), [0, 270]);
        let source_ink = pdfium_ink(&source, 1);
        assert!(source_ink > 1000, "fixture page 2 is inked: {source_ink}");

        let reordered = reorder(source.clone(), &[1, 0], &mut none()).unwrap();
        let case = format!("inherit_resources={inherit_resources}");
        let read = pdfium_pages(&reordered.bytes);
        assert_eq!(read[0], ("Page 2".to_string(), 270), "{case}");
        assert_eq!(read[1], ("Page 1".to_string(), 0), "{case}");
        assert_eq!(lopdf_rotations(&reordered.bytes), [270, 0], "{case}");
        assert_eq!(
            page_size(&reordered.bytes, 0),
            page_size(&source, 1),
            "{case}"
        );
        let ink = pdfium_ink(&reordered.bytes, 0);
        assert!(
            ink.abs_diff(source_ink) <= source_ink / 50,
            "{case}: moved page ink {ink}, source {source_ink}"
        );
        fixture::assert_readable_everywhere(&reordered.bytes);
        // Page 2 inherits its /MediaBox, which PDFium cannot read, so the
        // reorder is assembled instead and says what that drops.
        assert!(reordered.dropped.outlines, "{case}");
        assert_eq!(
            reordered.replace_refusal(),
            Some(ReplaceRefusal::NewDocument),
            "{case}"
        );
        // The safe writer accepts it.
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("inherited.pdf");
        std::fs::write(&path, &source).unwrap();
        let target = OutputTarget::tagged_next_to(&path, "reordered").unwrap();
        reordered.write(&path, &target).unwrap();
    }
}

/// Finding 1, verification side: a page that turned blank fails the S3
/// check even when its text and rotation match.
#[test]
fn a_blank_page_fails_verification_against_an_inked_source() {
    let source = inherited(false);
    let reordered = reorder(source, &[1, 0], &mut none()).unwrap();
    // Same text and rotation, but no Form XObject drawing.
    let mut w = fixture::Writer::new();
    let catalog = w.reserve();
    let root = w.reserve();
    let (p1, p2) = (w.reserve(), w.reserve());
    let helv = w.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let c1 = w.stream("", b"BT /F1 24 Tf 0 0 0 rg 36 200 Td (Page 2) Tj ET");
    let c2 = w.stream("", b"BT /F1 24 Tf 0 0 0 rg 36 36 Td (Page 1) Tj ET");
    for (page, content, extra) in [
        (p1, c1, "/MediaBox [0 0 400 250] /Rotate 270"),
        (p2, c2, "/MediaBox [0 0 300 200]"),
    ] {
        w.set(
            page,
            format!(
                "<< /Type /Page /Parent {root} 0 R {extra} /Resources << /Font << /F1 {helv} 0 R >> >> \
                 /Contents {content} 0 R >>"
            ),
        );
    }
    w.set(
        root,
        format!("<< /Type /Pages /Kids [{p1} 0 R {p2} 0 R] /Count 2 >>"),
    );
    w.set(catalog, format!("<< /Type /Catalog /Pages {root} 0 R >>"));
    let undrawn = w.finish(catalog);
    let document = PdfDocument::open(undrawn, None).unwrap();
    let error = verify_pages(&document, &reordered.pages).unwrap_err();
    assert!(error.contains("page 1 renders"), "{error}");
    // Control: the real output passes.
    let document = PdfDocument::open(reordered.bytes.clone(), None).unwrap();
    verify_pages(&document, &reordered.pages).unwrap();
}

/// Finding 2: a signed original is never replaced by a full rewrite; the
/// loss is reported up front and a new file is still allowed.
#[test]
fn replacing_a_signed_original_is_refused_and_a_new_file_is_allowed() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("signed.pdf");
    let signed = fixture::signed();
    std::fs::write(&path, &signed).unwrap();
    let file = SourceFile::read(&path).unwrap();
    let turned = rotate(file, &[0], Rotation::Clockwise90, &mut none()).unwrap();
    assert!(turned.dropped.signatures);
    let error = turned.write(&path, &OutputTarget::Replace).unwrap_err();
    assert!(
        matches!(
            error,
            OutputError::ReplaceNotAllowed(ReplaceRefusal::MayBeSigned)
        ),
        "{error}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), signed, "original untouched");
    let names: Vec<_> = std::fs::read_dir(folder.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["signed.pdf"], "nothing else written");
    let target = OutputTarget::tagged_next_to(&path, "rotated").unwrap();
    let copy = turned.write(&path, &target).unwrap();
    assert_eq!(copy.path, folder.path().join("signed (rotated).pdf"));
    // Assembled outputs report it too.
    let merged = merge(vec![plain(1, 0.1), signed], &mut none()).unwrap();
    assert!(merged.dropped.signatures);
    // Control: an unsigned source reports nothing.
    let plain_turn = rotate(plain(1, 0.1), &[0], Rotation::Clockwise90, &mut none()).unwrap();
    assert!(!plain_turn.dropped.signatures);
}

/// Finding 3: a replacement is bound to the revision the operation read.
#[test]
fn replace_is_bound_to_the_source_revision_the_operation_read() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("doc.pdf");
    let v1 = plain(1, 0.1);
    std::fs::write(&path, &v1).unwrap();
    let file = SourceFile::read(&path).unwrap();
    let stale = rotate(file, &[0], Rotation::Clockwise90, &mut none()).unwrap();
    // A newer revision appears at the same path.
    let v2 = plain(2, 0.6);
    std::fs::write(&path, &v2).unwrap();
    let error = stale.write(&path, &OutputTarget::Replace).unwrap_err();
    assert!(matches!(error, OutputError::RevisionConflict), "{error}");
    assert_eq!(std::fs::read(&path).unwrap(), v2, "newer revision kept");
    let names: Vec<_> = std::fs::read_dir(folder.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["doc.pdf"], "no backup or staging left");
    // An unrelated file is not a valid target either.
    let other = folder.path().join("other.pdf");
    let other_bytes = plain(3, 0.9);
    std::fs::write(&other, &other_bytes).unwrap();
    let error = stale.write(&other, &OutputTarget::Replace).unwrap_err();
    assert!(
        matches!(
            error,
            OutputError::ReplaceNotAllowed(ReplaceRefusal::OtherFile)
        ),
        "{error}"
    );
    assert_eq!(std::fs::read(&other).unwrap(), other_bytes);
    // Another file with the same bytes moved onto the path is not the file
    // the operation read (Unix records its identity).
    #[cfg(unix)]
    {
        let file = SourceFile::read(&path).unwrap();
        let bound = rotate(file, &[0], Rotation::Clockwise90, &mut none()).unwrap();
        let twin = folder.path().join("twin.pdf");
        std::fs::write(&twin, &v2).unwrap();
        std::fs::rename(&twin, &path).unwrap();
        let error = bound.write(&path, &OutputTarget::Replace).unwrap_err();
        assert!(matches!(error, OutputError::RevisionConflict), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), v2);
    }
    // Control: an operation on the current revision replaces it.
    let file = SourceFile::read(&path).unwrap();
    let fresh = rotate(file, &[1], Rotation::Clockwise90, &mut none()).unwrap();
    fresh.write(&path, &OutputTarget::Replace).unwrap();
    assert_eq!(lopdf_rotations(&std::fs::read(&path).unwrap()), [0, 90]);
}

/// Page numbers (1-based) that the link annotations on 1-based page
/// `page` point to, as lopdf reads their `/Dest`.
fn link_targets(bytes: &[u8], page: u32) -> Vec<u32> {
    let document = Document::load_mem(bytes).unwrap();
    let pages = document.get_pages();
    let number_of = |id| pages.iter().find(|(_, &p)| p == id).map(|(&n, _)| n);
    let dict = document.get_dictionary(pages[&page]).unwrap();
    let Ok(annots) = dict.get(b"Annots") else {
        return Vec::new();
    };
    let annots = match annots {
        Object::Reference(id) => document.get_object(*id).unwrap().as_array().unwrap(),
        other => other.as_array().unwrap(),
    };
    annots
        .iter()
        .filter_map(|annot| {
            let annot = match annot {
                Object::Reference(id) => document.get_dictionary(*id).ok()?,
                other => other.as_dict().ok()?,
            };
            if annot.get(b"Subtype").and_then(Object::as_name).ok() != Some(&b"Link"[..]) {
                return None;
            }
            let dest = annot.get(b"Dest").ok()?.as_array().ok()?;
            number_of(dest.first()?.as_reference().ok()?)
        })
        .collect()
}

/// Finding 4: merge and extract keep an internal link whose target page is
/// in the output, remapped to the new page, and report any they lose.
#[test]
fn internal_links_follow_their_pages_or_are_reported() {
    let source = fixture::structure();
    assert_eq!(link_targets(&source, 1), [2]);

    let merged = merge(vec![source.clone(), plain(2, 0.2)], &mut none()).unwrap();
    assert_eq!(link_targets(&merged.bytes, 1), [2]);
    assert_eq!(merged.dropped.internal_links, 0);

    // Order swapped: the link on (output) page 2 leads to (output) page 1.
    let swapped = extract(source.clone(), &[1, 0], &mut none()).unwrap();
    assert_eq!(link_targets(&swapped.bytes, 2), [1]);
    assert_eq!(swapped.dropped.internal_links, 0);

    // The target page is not in the output: the loss is reported.
    let alone = extract(source.clone(), &[0], &mut none()).unwrap();
    assert_eq!(link_targets(&alone.bytes, 1), Vec::<u32>::new());
    assert_eq!(alone.dropped.internal_links, 1);
    let deleted = delete(source.clone(), &[1], &mut none()).unwrap();
    assert_eq!(deleted.dropped.internal_links, 1);

    // In place, links keep their targets.
    let reordered = reorder(source, &[1, 0, 2, 3], &mut none()).unwrap();
    assert_eq!(link_targets(&reordered.bytes, 2), [1]);
    assert_eq!(reordered.dropped.internal_links, 0);
}

// ---- r2 review regressions (#3406) ----

/// Exact BGRA render of page `index`, 400 px wide.
fn exact_render(bytes: &[u8], index: usize) -> Vec<u8> {
    PdfDocument::open(bytes.to_vec(), None)
        .unwrap()
        .render(index, 400)
        .unwrap()
        .bgra
}

/// The effective (inherited) page box `key` of zero-based page `index`, as
/// lopdf reads it.
fn lopdf_box(bytes: &[u8], index: usize, key: &[u8]) -> Vec<f32> {
    let document = Document::load_mem(bytes).unwrap();
    let id = document.get_pages()[&(index as u32 + 1)];
    let mut dict = document.get_dictionary(id).unwrap();
    loop {
        if let Ok(array) = dict.get(key).and_then(Object::as_array) {
            break array.iter().map(|n| n.as_float().unwrap()).collect();
        }
        let parent = dict.get(b"Parent").and_then(Object::as_reference).unwrap();
        dict = document.get_dictionary(parent).unwrap();
    }
}

fn file_names(folder: &std::path::Path) -> Vec<std::ffi::OsString> {
    let mut names: Vec<_> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    names
}

/// r2 finding 1: a reorder never publishes a page whose content or page
/// boxes changed, even when its ink count is the same. It is either exact in
/// place or rebuilt as a new document that cannot replace the original.
#[test]
fn reorder_keeps_every_pages_content_and_boxes_or_never_replaces() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("doc.pdf");

    // Re-parenting page 2 would swap its inherited /Fm1 for the root's
    // same-sized rectangle elsewhere: same ink, different page.
    let source = branched(Branched {
        inherit_resources: true,
        root_resources: true,
        own_media: true,
        ..Branched::default()
    });
    std::fs::write(&path, &source).unwrap();
    let file = SourceFile::read(&path).unwrap();
    let reordered = reorder(file, &[1, 0], &mut none()).unwrap();
    assert!(
        exact_render(&reordered.bytes, 0) == exact_render(&source, 1),
        "moved page 2 must look exactly like its source page"
    );
    assert!(exact_render(&reordered.bytes, 1) == exact_render(&source, 0));
    let error = reordered.write(&path, &OutputTarget::Replace).unwrap_err();
    assert_eq!(std::fs::read(&path).unwrap(), source, "original untouched");
    assert_eq!(file_names(folder.path()), ["doc.pdf"]);
    assert!(
        matches!(
            error,
            OutputError::ReplaceNotAllowed(ReplaceRefusal::NewDocument)
        ),
        "{error}"
    );

    // Inherited /MediaBox and /CropBox keep their own values.
    let source = branched(Branched {
        crop: true,
        ..Branched::default()
    });
    let reordered = reorder(source.clone(), &[1, 0], &mut none()).unwrap();
    assert_eq!(
        lopdf_box(&reordered.bytes, 0, b"MediaBox"),
        [0., 0., 400., 250.]
    );
    assert_eq!(
        lopdf_box(&reordered.bytes, 0, b"CropBox"),
        [0., 0., 350., 220.]
    );
    assert_eq!(lopdf_rotations(&reordered.bytes), [270, 0]);
    assert_eq!(
        reordered.replace_refusal(),
        Some(ReplaceRefusal::NewDocument)
    );

    // Control: own /MediaBox, inherited /Rotate and /CropBox, own resources:
    // exact in place, catalog kept, and it may replace the file it read.
    let source = branched(Branched {
        own_media: true,
        crop: true,
        ..Branched::default()
    });
    std::fs::write(&path, &source).unwrap();
    let file = SourceFile::read(&path).unwrap();
    let reordered = reorder(file, &[1, 0], &mut none()).unwrap();
    assert_eq!(reordered.dropped, Dropped::default());
    assert_eq!(reordered.replace_refusal(), None);
    assert!(catalog_has(&reordered.bytes, b"Outlines"));
    assert_eq!(
        lopdf_box(&reordered.bytes, 0, b"MediaBox"),
        [0., 0., 400., 250.]
    );
    assert_eq!(
        lopdf_box(&reordered.bytes, 0, b"CropBox"),
        [0., 0., 350., 220.]
    );
    assert_eq!(lopdf_rotations(&reordered.bytes), [270, 0]);
    assert!(exact_render(&reordered.bytes, 0) == exact_render(&source, 1));
    reordered.write(&path, &OutputTarget::Replace).unwrap();
}

/// r2 finding 2: the reorder fallback is a new document; it never replaces
/// the original and reports the embedded files it does not keep.
#[test]
fn reorder_fallback_never_replaces_and_reports_lost_attachments() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("report.pdf");
    // Page 2 renders blank once moved away from B's resources: fallback.
    let source = branched(Branched {
        inherit_resources: true,
        own_media: true,
        attachment: true,
        ..Branched::default()
    });
    std::fs::write(&path, &source).unwrap();
    let file = SourceFile::read(&path).unwrap();
    let reordered = reorder(file, &[1, 0], &mut none()).unwrap();
    let error = reordered.write(&path, &OutputTarget::Replace).unwrap_err();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        source,
        "original and its attachment kept"
    );
    assert_eq!(file_names(folder.path()), ["report.pdf"]);
    assert!(
        matches!(
            error,
            OutputError::ReplaceNotAllowed(ReplaceRefusal::NewDocument)
        ),
        "{error}"
    );
    assert!(reordered.dropped.attachments);
    assert!(!catalog_has(&reordered.bytes, b"Names"));
    // A new file is allowed.
    let target = OutputTarget::tagged_next_to(&path, "reordered").unwrap();
    reordered.write(&path, &target).unwrap();

    // Control: an exact in-place reorder keeps the attachment.
    let source = branched(Branched {
        own_media: true,
        attachment: true,
        ..Branched::default()
    });
    let reordered = reorder(source, &[1, 0], &mut none()).unwrap();
    assert!(catalog_has(&reordered.bytes, b"Names"));
    assert_eq!(reordered.dropped, Dropped::default());
}

/// A one-page document with a signature field `/Kids`-nested under a
/// parent field, and/or a catalog `/Perms /DocMDP` entry.
fn nested_signature(acroform: bool, perms: bool) -> Vec<u8> {
    let mut w = fixture::Writer::new();
    let catalog = w.reserve();
    let pages = w.reserve();
    let page = w.reserve();
    let parent = w.reserve();
    let helv = w.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let signature = w.add(format!(
        "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached \
         /M (D:20261201000000Z) /ByteRange [0 10 20 30] /Contents <{}> >>",
        "0".repeat(64)
    ));
    let widget = w.add(format!(
        "<< /Type /Annot /Subtype /Widget /F 132 /P {page} 0 R /Rect [0 0 0 0] \
         /Parent {parent} 0 R /FT /Sig /T (Approval) /V {signature} 0 R >>"
    ));
    w.set(parent, format!("<< /T (Approvals) /Kids [{widget} 0 R] >>"));
    let content = w.stream("", b"BT /F1 24 Tf 36 36 Td (Signed page) Tj ET");
    w.set(
        page,
        format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 300 200] \
             /Resources << /Font << /F1 {helv} 0 R >> >> /Contents {content} 0 R \
             /Annots [{widget} 0 R] >>"
        ),
    );
    w.set(
        pages,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"),
    );
    let mut extra = String::new();
    if acroform {
        let form = w.add(format!("<< /Fields [{parent} 0 R] /SigFlags 3 >>"));
        extra += &format!("/AcroForm {form} 0 R ");
    }
    if perms {
        extra += &format!("/Perms << /DocMDP {signature} 0 R >> ");
    }
    w.set(
        catalog,
        format!("<< /Type /Catalog /Pages {pages} 0 R {extra}>>"),
    );
    w.finish(catalog)
}

/// r2 finding 3: a signature PDFium 8125 does not count (a nested field,
/// `/Perms /DocMDP`) still blocks a replacement, and so does any form,
/// because signed status cannot be established for it.
#[test]
fn replace_refuses_nested_signatures_doc_mdp_and_any_form() {
    let folder = tempfile::tempdir().unwrap();
    let cases = [
        ("nested", nested_signature(true, false)),
        ("nested-docmdp", nested_signature(true, true)),
        ("docmdp-only", nested_signature(false, true)),
        ("unsigned-form", fixture::forms(false)),
    ];
    for (name, bytes) in cases {
        let path = folder.path().join(format!("{name}.pdf"));
        std::fs::write(&path, &bytes).unwrap();
        let file = SourceFile::read(&path).unwrap();
        let turned = rotate(file, &[0], Rotation::Clockwise90, &mut none()).unwrap();
        let error = turned.write(&path, &OutputTarget::Replace).unwrap_err();
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "{name}: untouched");
        assert!(
            matches!(
                error,
                OutputError::ReplaceNotAllowed(ReplaceRefusal::MayBeSigned)
            ),
            "{name}: {error}"
        );
        assert_eq!(
            turned.dropped.signatures,
            name != "unsigned-form",
            "{name}: signature reported"
        );
        // A new file is still allowed.
        let target = OutputTarget::tagged_next_to(&path, "rotated").unwrap();
        turned.write(&path, &target).unwrap();
    }
    // Control: a plain document without a form is replaced.
    let path = folder.path().join("plain.pdf");
    std::fs::write(&path, plain(1, 0.2)).unwrap();
    let file = SourceFile::read(&path).unwrap();
    let turned = rotate(file, &[0], Rotation::Clockwise90, &mut none()).unwrap();
    assert!(!turned.dropped.signatures);
    turned.write(&path, &OutputTarget::Replace).unwrap();
}

/// r2 finding 4: merge, extract and split are new documents and never
/// replace a file, whichever path is given and whatever bytes it holds.
#[test]
fn merge_extract_and_split_never_replace_a_file() {
    let folder = tempfile::tempdir().unwrap();
    let first = folder.path().join("a.pdf");
    let second = folder.path().join("b.pdf");
    let bytes = plain(1, 0.4);
    std::fs::write(&first, &bytes).unwrap();
    std::fs::write(&second, &bytes).unwrap();
    let merged = merge(
        vec![
            std::fs::read(&first).unwrap(),
            std::fs::read(&second).unwrap(),
        ],
        &mut none(),
    )
    .unwrap();
    for path in [&second, &first] {
        let error = merged.write(path, &OutputTarget::Replace).unwrap_err();
        assert_eq!(std::fs::read(path).unwrap(), bytes, "{path:?} untouched");
        assert!(
            matches!(
                error,
                OutputError::ReplaceNotAllowed(ReplaceRefusal::NewDocument)
            ),
            "{error}"
        );
    }
    assert_eq!(file_names(folder.path()), ["a.pdf", "b.pdf"]);
    assert_eq!(merged.replace_refusal(), Some(ReplaceRefusal::NewDocument));
    let pages = plain(3, 0.4);
    let extracted = extract(pages.clone(), &[0, 1, 2], &mut none()).unwrap();
    assert_eq!(
        extracted.replace_refusal(),
        Some(ReplaceRefusal::NewDocument)
    );
    let parts = split(
        pages,
        &Split::Every(NonZeroUsize::new(2).unwrap()),
        &mut none(),
    )
    .unwrap();
    assert!(parts
        .iter()
        .all(|part| part.replace_refusal() == Some(ReplaceRefusal::NewDocument)));
}
