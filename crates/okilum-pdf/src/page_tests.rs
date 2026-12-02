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
fn reorder_moves_pages_and_reports_dropped_outlines_and_form() {
    let source = fixture::structure();
    let reordered = reorder(source.clone(), &[3, 1, 0, 2], &mut none()).unwrap();
    let read = pdfium_pages(&reordered.bytes);
    assert_eq!(read[0].0, "Page 4");
    assert_eq!(read[1].0, "Page 2");
    assert!(read[2].0.starts_with("Page 1"));
    assert_eq!(read[3].0, "Page 3");
    assert_eq!(lopdf_rotations(&reordered.bytes), [270, 0, 0, 90]);
    assert!(reordered.dropped.outlines && reordered.dropped.form);
    assert!(!catalog_has(&reordered.bytes, b"Outlines"));
    assert!(!catalog_has(&reordered.bytes, b"AcroForm"));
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
    assert!(turned.dropped.outlines);
    assert!(!catalog_has(&turned.bytes, b"Outlines"));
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
    assert!(kept.dropped.outlines && kept.dropped.form);
    assert!(!catalog_has(&kept.bytes, b"Outlines"));
    assert!(!catalog_has(&kept.bytes, b"AcroForm"));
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
    let target = "report (merged).pdf";
    let published = merged.write(&source_path, target).unwrap();
    assert_eq!(published.path, folder.path().join("report (merged).pdf"));
    assert_eq!(published.pages, 6);
    assert_eq!(std::fs::read(&published.path).unwrap(), merged.bytes);
    // The new-file default never overwrites: the next one gets a suffix.
    let again = merged.write(&source_path, target).unwrap();
    assert_eq!(again.path, folder.path().join("report (merged) 2.pdf"));
    assert_eq!(
        std::fs::read(&source_path).unwrap(),
        source,
        "source untouched"
    );

    let first = extract(source.clone(), &[0, 1, 2], &mut none()).unwrap();
    let target = "report (pages 1-3).pdf";
    let published = first.write(&source_path, target).unwrap();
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

    assert_eq!(std::fs::read(&source_path).unwrap(), source);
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
    hidden_form: bool,
    named_bookmark: bool,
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
        if options.hidden_form {
            b"0.2 0.4 0.8 rg 355 60 40 120 re f"
        } else {
            b"0.2 0.4 0.8 rg 20 60 200 120 re f"
        },
    );
    let resources = format!("<< /Font << /F1 {helv} 0 R >> /XObject << /Fm1 {form} 0 R >> >>");
    let c1 = w.stream("", b"BT /F1 24 Tf 0 0 0 rg 36 36 Td (Page 1) Tj ET");
    let c2 = w.stream(
        "",
        b"q /Fm1 Do Q BT /F1 24 Tf 0 0 0 rg 36 200 Td (Page 2) Tj ET",
    );
    let annots = if options.named_bookmark {
        let link = w.add(
            "<< /Type /Annot /Subtype /Link /Rect [0 0 20 20] /Border [0 0 0] \
             /A << /S /GoTo /D (chapter) >> >>",
        );
        format!("/Annots [{link} 0 R]")
    } else {
        String::new()
    };
    w.set(
        p1,
        format!(
            "<< /Type /Page /Parent {a} 0 R /MediaBox [0 0 300 200] /Resources {resources} \
             /Contents {c1} 0 R {annots} >>"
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
            if options.hidden_form {
                b"0.8 0.2 0.2 rg 355 60 40 120 re f"
            } else {
                b"0.8 0.2 0.2 rg 160 20 200 120 re f"
            },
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
    let dest = if options.named_bookmark {
        "(chapter)".to_string()
    } else {
        format!("[{p1} 0 R /Fit]")
    };
    let entry = w.add(format!(
        "<< /Title (Start) /Parent {outlines} 0 R /Dest {dest} >>"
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
    } else if options.named_bookmark {
        format!("/Names << /Dests << /Names [(chapter) [{p2} 0 R /Fit]] >> >>")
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
        assert!(reordered.dropped.outlines, "{case}");
        // The safe writer accepts it.
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("inherited.pdf");
        std::fs::write(&path, &source).unwrap();
        reordered.write(&path, "inherited (reordered).pdf").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), source);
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

#[test]
fn a_signed_original_is_untouched_when_a_copy_is_published() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("signed.pdf");
    let source = fixture::signed();
    std::fs::write(&path, &source).unwrap();
    let turned = rotate(source.clone(), &[0], Rotation::Clockwise90, &mut none()).unwrap();
    assert!(turned.dropped.signatures);
    let copy = turned.write(&path, "signed.pdf").unwrap();
    assert_eq!(copy.path, folder.path().join("signed 2.pdf"));
    assert!(copy.displaced_backup.is_none());
    assert_eq!(std::fs::read(&path).unwrap(), source);

    let merged = merge(vec![source, plain(1, 0.3)], &mut none()).unwrap();
    assert!(merged.dropped.signatures);
}

fn link_annotations(document: &Document, page: lopdf::ObjectId) -> Vec<&lopdf::Dictionary> {
    let dict = document.get_dictionary(page).unwrap();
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
            (annot.get(b"Subtype").and_then(Object::as_name).ok() == Some(&b"Link"[..]))
                .then_some(annot)
        })
        .collect()
}

fn link_targets(bytes: &[u8], page: u32) -> Vec<u32> {
    let document = Document::load_mem(bytes).unwrap();
    let pages = document.get_pages();
    link_annotations(&document, pages[&page])
        .into_iter()
        .filter_map(|link| {
            if let Ok(action) = link.get(b"A").and_then(Object::as_dict) {
                assert_eq!(action.get(b"S").unwrap().as_name().unwrap(), b"URI");
                return None;
            }
            let dest = link.get(b"Dest").unwrap().as_array().unwrap();
            let id = dest[0].as_reference().unwrap();
            Some(
                pages
                    .iter()
                    .find(|(_, &page)| page == id)
                    .map(|(&n, _)| n)
                    .unwrap(),
            )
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
    assert!(link_targets(&deleted.bytes, 1).is_empty());
    assert_eq!(deleted.dropped.internal_links, 1);
    let document = Document::load_mem(&deleted.bytes).unwrap();
    assert_eq!(
        link_annotations(&document, document.get_pages()[&1]).len(),
        1,
        "the URI link survives"
    );

    // Reorder also remaps retained links.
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

#[test]
fn reorder_keeps_effective_page_content_and_boxes() {
    for source in [
        branched(Branched {
            inherit_resources: true,
            root_resources: true,
            own_media: true,
            crop: true,
            ..Branched::default()
        }),
        branched(Branched {
            crop: true,
            ..Branched::default()
        }),
    ] {
        let reordered = reorder(source.clone(), &[1, 0], &mut none()).unwrap();
        assert!(exact_render(&reordered.bytes, 0) == exact_render(&source, 1));
        assert!(exact_render(&reordered.bytes, 1) == exact_render(&source, 0));
        assert_eq!(
            lopdf_box(&reordered.bytes, 0, b"MediaBox"),
            [0., 0., 400., 250.]
        );
        assert_eq!(
            lopdf_box(&reordered.bytes, 0, b"CropBox"),
            [0., 0., 350., 220.]
        );
        assert_eq!(lopdf_rotations(&reordered.bytes), [270, 0]);
        assert!(reordered.dropped.outlines);
    }
}

#[test]
fn reorder_reports_attachments_omitted_from_the_copy() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("report.pdf");
    let source = branched(Branched {
        inherit_resources: true,
        own_media: true,
        attachment: true,
        ..Branched::default()
    });
    std::fs::write(&path, &source).unwrap();
    let reordered = reorder(source.clone(), &[1, 0], &mut none()).unwrap();
    assert!(reordered.dropped.attachments);
    assert!(!catalog_has(&reordered.bytes, b"Names"));
    reordered.write(&path, "report (reordered).pdf").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), source);
}

#[test]
fn every_page_op_creates_a_copy_even_if_the_target_names_an_input() {
    let folder = tempfile::tempdir().unwrap();
    let first = folder.path().join("a.pdf");
    let second = folder.path().join("b.pdf");
    let input = plain(2, 0.3);
    std::fs::write(&first, &input).unwrap();
    std::fs::write(&second, &input).unwrap();

    let mut outputs = vec![
        merge(vec![input.clone(), input.clone()], &mut none()).unwrap(),
        extract(input.clone(), &[0], &mut none()).unwrap(),
        reorder(input.clone(), &[1, 0], &mut none()).unwrap(),
        rotate(input.clone(), &[0], Rotation::Clockwise90, &mut none()).unwrap(),
        delete(input.clone(), &[0], &mut none()).unwrap(),
    ];
    outputs.extend(split(input.clone(), &Split::Every(NonZeroUsize::MIN), &mut none()).unwrap());
    for (i, output) in outputs.into_iter().enumerate() {
        let copy = output.write(&first, "b.pdf").unwrap();
        assert_eq!(copy.path, folder.path().join(format!("b {}.pdf", i + 2)));
        assert!(copy.displaced_backup.is_none());
        assert_eq!(std::fs::read(&first).unwrap(), input);
        assert_eq!(std::fs::read(&second).unwrap(), input);
    }
    assert_eq!(file_names(folder.path()).len(), 9);
}

#[test]
fn r3_reorder_preserves_content_outside_the_crop_box() {
    let source = branched(Branched {
        inherit_resources: true,
        root_resources: true,
        own_media: true,
        crop: true,
        hidden_form: true,
        ..Branched::default()
    });
    let reordered = reorder(source.clone(), &[1, 0], &mut none()).unwrap();
    assert_eq!(
        lopdf_box(&reordered.bytes, 0, b"CropBox"),
        [0., 0., 350., 220.]
    );
    assert!(exact_render(&source, 1) == exact_render(&reordered.bytes, 0));
    let expanded = |bytes: &[u8], index: usize| {
        let mut pdf = Document::load_mem(bytes).unwrap();
        let page = pdf.get_pages()[&(index as u32 + 1)];
        pdf.get_object_mut(page)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("CropBox", vec![0.into(), 0.into(), 400.into(), 250.into()]);
        let mut bytes = Vec::new();
        pdf.save_to(&mut bytes).unwrap();
        exact_render(&bytes, index)
    };
    let original = expanded(&source, 1);
    assert!(
        original != exact_render(&source, 1),
        "expanding the crop exposes the drawing"
    );
    assert!(
        original == expanded(&reordered.bytes, 0),
        "the drawing outside the original crop changed"
    );
}

#[test]
fn r3_subsets_drop_bookmarks_and_links_to_omitted_pages() {
    let source = branched(Branched {
        named_bookmark: true,
        ..Branched::default()
    });
    assert!(catalog_has(&source, b"Outlines"));
    assert!(catalog_has(&source, b"Names"));
    for output in [
        delete(source.clone(), &[1], &mut none()).unwrap(),
        extract(source.clone(), &[0], &mut none()).unwrap(),
        split(source, &Split::Every(NonZeroUsize::MIN), &mut none())
            .unwrap()
            .remove(0),
    ] {
        assert!(
            !catalog_has(&output.bytes, b"Outlines"),
            "bookmark points to an omitted page"
        );
        assert!(
            !catalog_has(&output.bytes, b"Names"),
            "named destination points to an omitted page"
        );
        assert!(output.dropped.outlines);
        let document = Document::load_mem(&output.bytes).unwrap();
        assert!(link_annotations(&document, document.get_pages()[&1]).is_empty());
        assert_eq!(output.dropped.internal_links, 1);
    }
}

/// One page of text plus a red mark in an optional content group (layer).
/// `/OCProperties` uses `config` as the default configuration `/D`; `big`
/// makes the mark large enough for the ink check to see it. From the r4
/// review of #3406.
fn layered(config: &str, big: bool, catalog_extra: &str) -> Vec<u8> {
    let mut w = fixture::Writer::new();
    let catalog = w.reserve();
    let pages = w.reserve();
    let page = w.reserve();
    let helv = w.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let ocg = w.add("<< /Type /OCG /Name (Draft stamp) >>");
    let content: &[u8] = if big {
        b"BT /F1 24 Tf 0 0 0 rg 36 150 Td (Visible text line) Tj ET /OC /L1 BDC 0.8 0.2 0.2 rg 20 20 260 100 re f EMC"
    } else {
        b"BT /F1 24 Tf 0 0 0 rg 36 150 Td (Visible text line) Tj ET BT /F1 24 Tf 0 0 0 rg 36 110 Td (Second visible line) Tj ET /OC /L1 BDC 0.8 0.2 0.2 rg 270 10 6 6 re f EMC"
    };
    let c = w.stream("", content);
    w.set(
        page,
        format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 300 200] \
             /Resources << /Font << /F1 {helv} 0 R >> /Properties << /L1 {ocg} 0 R >> >> \
             /Contents {c} 0 R >>"
        ),
    );
    w.set(
        pages,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"),
    );
    let config = config.replace("{ocg}", &ocg.to_string());
    w.set(
        catalog,
        format!(
            "<< /Type /Catalog /Pages {pages} 0 R {catalog_extra} \
             /OCProperties << /OCGs [{ocg} 0 R] /D << /Order [{ocg} 0 R] {config} >> >> >>"
        ),
    );
    w.finish(catalog)
}

fn hidden_layer(big: bool) -> Vec<u8> {
    layered("/OFF [{ocg} 0 R]", big, "")
}

/// Fails on 9861add5a (r4 blocking finding): a layer the source keeps OFF
/// became visible in the extracted copy, `dropped` was empty and the copy was
/// published. Written against the error text so the same test compiles there.
#[test]
fn a_hidden_layer_never_becomes_visible_in_a_published_copy() {
    for big in [false, true] {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("layers.pdf");
        let source = hidden_layer(big);
        std::fs::write(&path, &source).unwrap();
        match extract(source.clone(), &[0], &mut none()) {
            Err(error) => assert!(error.to_string().contains("layers"), "{error}"),
            Ok(output) => {
                let same = exact_render(&source, 0) == exact_render(&output.bytes, 0);
                let written = output.write(&path, "layers (copy).pdf");
                assert!(
                    same || written.is_err(),
                    "big={big}: hidden layer became visible (ink {} -> {}), dropped={:?}, \
                     and the copy was published",
                    pdfium_ink(&source, 0),
                    pdfium_ink(&output.bytes, 0),
                    output.dropped,
                );
            }
        }
        assert_eq!(std::fs::read(&path).unwrap(), source, "source untouched");
        assert_eq!(file_names(folder.path()), ["layers.pdf"]);
    }
}

/// One page of text plus a 6 × 6 pt red stamp in marked content `/OC /First`,
/// where the page `/Properties` maps `/First` to an indirect optional content
/// membership dictionary over one group. `rule` is the `/OCMD`'s visibility
/// policy. The group is ON in the default configuration (no `/OFF` name
/// anywhere). From the r5 review of #3406: PDFium's page import does not
/// remap a resource named `First`, so the rule is lost in the copy.
fn membership(rule: &str) -> Vec<u8> {
    let mut w = fixture::Writer::new();
    let catalog = w.reserve();
    let pages = w.reserve();
    let page = w.reserve();
    let helv = w.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let ocg = w.add("<< /Type /OCG /Name (Draft stamp) >>");
    let rule = rule.replace("{ocg}", &ocg.to_string());
    let ocmd = w.add(format!("<< /Type /OCMD /OCGs [{ocg} 0 R] {rule} >>"));
    let c = w.stream(
        "",
        b"BT /F1 24 Tf 0 0 0 rg 36 150 Td (Visible text line) Tj ET BT /F1 24 Tf 0 0 0 rg 36 110 Td (Second visible line) Tj ET /OC /First BDC 0.8 0.2 0.2 rg 270 10 6 6 re f EMC",
    );
    w.set(
        page,
        format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 300 200] \
             /Resources << /Font << /F1 {helv} 0 R >> /Properties << /First {ocmd} 0 R >> >> \
             /Contents {c} 0 R >>"
        ),
    );
    w.set(
        pages,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"),
    );
    w.set(
        catalog,
        format!(
            "<< /Type /Catalog /Version /1.7 /Pages {pages} 0 R \
             /OCProperties << /OCGs [{ocg} 0 R] /D << /Order [{ocg} 0 R] >> >> >>"
        ),
    );
    w.finish(catalog)
}

/// Fails on 9b3b407bf (r5 blocking finding): a membership dictionary hides
/// the stamp with its group ON, so the `/OFF` scan accepted the source, and
/// the extracted copy showed the stamp and was published. Written against
/// the error text so the same test compiles there.
#[test]
fn content_hidden_by_a_membership_dictionary_never_becomes_visible() {
    // Control: with `/P /AnyOn` the stamp is drawn, so the fixture's ink
    // tells hidden from visible.
    let visible = pdfium_ink(&membership("/P /AnyOn"), 0);
    for rule in ["/P /AllOff", "/VE [/Not {ocg} 0 R]"] {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("layers.pdf");
        let source = membership(rule);
        assert!(pdfium_ink(&source, 0) < visible, "{rule}: stamp not hidden");
        std::fs::write(&path, &source).unwrap();
        match extract(source.clone(), &[0], &mut none()) {
            Err(error) => assert!(error.to_string().contains("layers"), "{rule}: {error}"),
            Ok(output) => {
                let same = exact_render(&source, 0) == exact_render(&output.bytes, 0);
                let written = output.write(&path, "layers (copy).pdf");
                assert!(
                    same || written.is_err(),
                    "{rule}: hidden content became visible (ink {} -> {}), dropped={:?}, \
                     and the copy was published",
                    pdfium_ink(&source, 0),
                    pdfium_ink(&output.bytes, 0),
                    output.dropped,
                );
            }
        }
        assert_eq!(std::fs::read(&path).unwrap(), source, "source untouched");
        assert_eq!(file_names(folder.path()), ["layers.pdf"]);
    }
}

#[test]
fn every_page_op_refuses_a_source_with_optional_content() {
    let hidden = hidden_layer(false);
    let refused = PageOpError::OptionalContent { source: 0 };
    assert_eq!(extract(hidden.clone(), &[0], &mut none()), Err(refused));
    assert_eq!(delete(hidden.clone(), &[0], &mut none()), Err(refused));
    assert_eq!(reorder(hidden.clone(), &[0], &mut none()), Err(refused));
    assert_eq!(
        rotate(hidden.clone(), &[0], Rotation::Clockwise90, &mut none()),
        Err(refused)
    );
    assert_eq!(
        split(
            hidden.clone(),
            &Split::Every(NonZeroUsize::MIN),
            &mut none()
        ),
        Err(refused)
    );
    let two = merge(vec![hidden.clone(), hidden.clone()], &mut none()).unwrap_err();
    assert_eq!(two, refused);
    // The second of three sources: the error names it.
    assert_eq!(
        merge(
            vec![plain(1, 0.1), hidden.clone(), plain(1, 0.5)],
            &mut none()
        ),
        Err(PageOpError::OptionalContent { source: 1 })
    );
    // Every OFF state, and membership dictionaries with every group ON.
    for source in [
        membership("/P /AllOff"),
        membership("/VE [/Not {ocg} 0 R]"),
        membership("/P /AnyOn"),
    ] {
        assert_eq!(extract(source, &[0], &mut none()), Err(refused));
    }
    for config in [
        "/BaseState /OFF",
        "/BaseState /OFF /ON []",
        "/AS [<< /Event /View /OCGs [{ocg} 0 R] /Category [/View] >>]",
    ] {
        let mut source = layered(config, false, "");
        if config.starts_with("/AS") {
            // The usage the /AS entry applies.
            source = with_view_usage_off(&source);
        }
        assert_eq!(extract(source, &[0], &mut none()), Err(refused), "{config}");
    }
}

/// `bytes` with every optional content group given a `/Usage` whose view
/// state is OFF.
fn with_view_usage_off(bytes: &[u8]) -> Vec<u8> {
    let mut document = Document::load_mem(bytes).unwrap();
    for object in document.objects.values_mut() {
        if let Ok(dict) = object.as_dict_mut() {
            if dict.get(b"Type").and_then(Object::as_name).ok() == Some(b"OCG".as_slice()) {
                let mut view = lopdf::Dictionary::new();
                view.set("ViewState", Object::Name(b"OFF".to_vec()));
                let mut usage = lopdf::Dictionary::new();
                usage.set("View", view);
                dict.set("Usage", usage);
            }
        }
    }
    let mut out = Vec::new();
    document.save_to(&mut out).unwrap();
    out
}

/// Layers that all draw by default are refused too: the copy would lose the
/// configuration and the page `/Properties` mapping (r5 review of #3406).
#[test]
fn layers_that_are_all_visible_are_refused_too() {
    for config in ["", "/ON [{ocg} 0 R]", "/BaseState /Unchanged"] {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("layers.pdf");
        let source = layered(config, false, "");
        std::fs::write(&path, &source).unwrap();
        assert_eq!(
            extract(source.clone(), &[0], &mut none()),
            Err(PageOpError::OptionalContent { source: 0 }),
            "{config}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), source, "source untouched");
        assert_eq!(file_names(folder.path()), ["layers.pdf"]);
    }
    // Control: the same page without /OCProperties is processed and has
    // nothing to report, even with an /Off name (a checkbox state).
    let mut w = fixture::Writer::new();
    let catalog = w.reserve();
    let pages = w.reserve();
    let page = w.add(format!(
        "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 300 200] /AS /Off >>"
    ));
    w.set(
        pages,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"),
    );
    w.set(catalog, format!("<< /Type /Catalog /Pages {pages} 0 R >>"));
    let unlayered = extract(w.finish(catalog), &[0], &mut none()).unwrap();
    assert!(unlayered.dropped.is_empty(), "{:?}", unlayered.dropped);
}

/// [`hidden_layer`] with `/OCProperties` packed in an ASCIIHex-encoded object
/// stream, with the catalog, behind an xref stream: neither name appears in
/// the raw bytes.
fn hidden_layer_in_object_stream() -> Vec<u8> {
    let content = b"BT /F1 24 Tf 0 0 0 rg 36 150 Td (Visible text line) Tj ET /OC /L1 BDC 0.8 0.2 0.2 rg 270 10 6 6 re f EMC";
    let packed = b"<< /OCGs [5 0 R] /D << /Order [5 0 R] /OFF [5 0 R] >> >>";
    let catalog = b"<< /Type /Catalog /Pages 2 0 R /OCProperties 7 0 R >> ";
    let header = format!("1 0 7 {} ", catalog.len()).into_bytes();
    let mut plain_stream = header.clone();
    plain_stream.extend_from_slice(catalog);
    plain_stream.extend_from_slice(packed);
    let hex: String = plain_stream
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<String>()
        + ">";
    let objects: Vec<(usize, Vec<u8>)> = vec![
        (2, b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec()),
        (
            3,
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << /Font << /F1 4 0 R >> /Properties << /L1 5 0 R >> >> /Contents 6 0 R >>".to_vec(),
        ),
        (4, b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec()),
        (5, b"<< /Type /OCG /Name (Draft stamp) >>".to_vec()),
        (6, {
            let mut s = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
            s.extend_from_slice(content);
            s.extend_from_slice(b"\nendstream");
            s
        }),
        (8, {
            let mut s = format!(
                "<< /Type /ObjStm /N 2 /First {} /Filter /ASCIIHexDecode /Length {} >>\nstream\n",
                header.len(),
                hex.len()
            )
            .into_bytes();
            s.extend_from_slice(hex.as_bytes());
            s.extend_from_slice(b"\nendstream");
            s
        }),
    ];
    let mut out = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets = [0usize; 10];
    for (id, body) in &objects {
        offsets[*id] = out.len();
        out.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    offsets[9] = out.len();
    let mut entries = Vec::new();
    for (id, &offset) in offsets.iter().enumerate() {
        let (kind, field, gen): (u8, u32, u16) = match id {
            0 => (0, 0, 65535),
            1 => (2, 8, 0),
            7 => (2, 8, 1),
            _ => (1, offset as u32, 0),
        };
        entries.push(kind);
        entries.extend_from_slice(&field.to_be_bytes());
        entries.extend_from_slice(&gen.to_be_bytes());
    }
    out.extend_from_slice(
        format!(
            "9 0 obj\n<< /Type /XRef /Size 10 /W [1 4 2] /Root 1 0 R /Length {} >>\nstream\n",
            entries.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&entries);
    out.extend_from_slice(
        format!("\nendstream\nendobj\nstartxref\n{}\n%%EOF\n", offsets[9]).as_bytes(),
    );
    out
}

#[test]
fn a_hidden_layer_packed_in_an_object_stream_is_refused() {
    let source = hidden_layer_in_object_stream();
    let has = |needle: &[u8]| source.windows(needle.len()).any(|w| w == needle);
    assert!(!has(b"/OCProperties") && !has(b"/OFF"));
    // The fixture opens and PDFium resolves the packed objects.
    let document = PdfDocument::open(source.clone(), None).unwrap();
    assert_eq!(document.page_text(0).unwrap().trim(), "Visible text line");
    assert_eq!(
        extract(source, &[0], &mut none()),
        Err(PageOpError::OptionalContent { source: 0 })
    );
}

#[test]
fn tagging_page_labels_and_document_info_are_reported_when_dropped() {
    let mut w = fixture::Writer::new();
    let catalog = w.reserve();
    let pages = w.reserve();
    let page = w.add(format!(
        "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 300 200] >>"
    ));
    let tree = w.add("<< /Type /StructTreeRoot >>");
    w.set(
        pages,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"),
    );
    w.set(
        catalog,
        format!(
            "<< /Type /Catalog /Pages {pages} 0 R /MarkInfo << /Marked true >> \
             /StructTreeRoot {tree} 0 R /PageLabels << /Nums [0 << /S /r >>] >> >>"
        ),
    );
    let mut source = w.finish(catalog);
    // Add document information through lopdf.
    let mut document = Document::load_mem(&source).unwrap();
    let mut info = lopdf::Dictionary::new();
    info.set("Title", Object::string_literal("Quarterly report"));
    let info = document.add_object(info);
    document.trailer.set("Info", info);
    source.clear();
    document.save_to(&mut source).unwrap();
    let output = extract(source, &[0], &mut none()).unwrap();
    assert_eq!(
        output.dropped,
        Dropped {
            tagged: true,
            page_labels: true,
            metadata: true,
            ..Dropped::default()
        }
    );
}

/// A single layer-free page carrying two distinct text lines and an optional
/// initial `/Rotate` value (placed on the page itself, or inherited from `/Pages`).
fn two_line_pdf(line1: &str, line2: &str, initial_rotate: u16, inherited: bool) -> Vec<u8> {
    let mut w = fixture::Writer::new();
    let catalog = w.reserve();
    let pages = w.reserve();
    let font = w.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let content = format!(
        "BT /F1 18 Tf 72 700 Td {} Tj ET\nBT /F1 18 Tf 72 640 Td {} Tj ET\n",
        fixture::text_string(line1),
        fixture::text_string(line2),
    );
    let stream = w.stream("", content.as_bytes());
    let (pages_rotate, page_rotate) = match (initial_rotate, inherited) {
        (0, _) => (String::new(), String::new()),
        (deg, true) => (format!(" /Rotate {deg}"), String::new()),
        (deg, false) => (String::new(), format!(" /Rotate {deg}")),
    };
    let page = w.add(format!(
        "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792]{page_rotate} \
         /Resources << /Font << /F1 {font} 0 R >> >> /Contents {stream} 0 R >>"
    ));
    w.set(
        pages,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1{pages_rotate} >>"),
    );
    w.set(catalog, format!("<< /Type /Catalog /Pages {pages} 0 R >>"));
    w.finish(catalog)
}

#[test]
fn rotating_multi_line_page_passes_publish_verification() {
    let dir = tempfile::tempdir().unwrap();
    for (initial_rotate, inherited) in [(0u16, false), (90, false), (90, true)] {
        let source = two_line_pdf(
            "First line of text",
            "Second line of text",
            initial_rotate,
            inherited,
        );
        let source_path = dir
            .path()
            .join(format!("source-{initial_rotate}-{inherited}.pdf"));
        std::fs::write(&source_path, &source).unwrap();
        for (label, rotation) in [
            ("cw90", Rotation::Clockwise90),
            ("180", Rotation::Rotate180),
            ("ccw90", Rotation::CounterClockwise90),
        ] {
            let turned = rotate(source.clone(), &[0], rotation, &mut none()).unwrap();
            let published = turned
                .write(
                    &source_path,
                    &format!("rot-{initial_rotate}-{inherited}-{label}.pdf"),
                )
                .unwrap_or_else(|e| {
                    panic!(
                        "initial_rotate={initial_rotate}, inherited={inherited}, {label}: publish failed: {e}"
                    )
                });
            let reopened =
                PdfDocument::open(std::fs::read(&published.path).unwrap(), None).unwrap();
            assert_eq!(
                reopened.page_rotation(0),
                Some(rotation.apply(initial_rotate))
            );
            verify_pages(&reopened, &turned.pages).unwrap();
        }
    }
}

#[test]
fn rotated_multi_line_page_with_changed_text_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let source = two_line_pdf("First line of text", "Second line of text", 0, false);
    let altered = two_line_pdf("First line of text", "Changed line text!", 0, false);
    let swapped = two_line_pdf("Second line of text", "First line of text", 0, false);
    let source_path = dir.path().join("source.pdf");
    std::fs::write(&source_path, &source).unwrap();
    for (label, rotation) in [
        ("cw90", Rotation::Clockwise90),
        ("180", Rotation::Rotate180),
        ("ccw90", Rotation::CounterClockwise90),
    ] {
        let expected = rotate(source.clone(), &[0], rotation, &mut none()).unwrap();
        for (kind, variant) in [("altered", &altered), ("swapped", &swapped)] {
            let tampered = rotate(variant.clone(), &[0], rotation, &mut none()).unwrap();
            let target = OutputTarget::NextTo(format!("tampered-{kind}-{label}.pdf"));
            let error = write_output(
                &source_path,
                &target,
                None,
                &tampered.bytes,
                expected.output_check(),
            )
            .unwrap_err();
            assert!(
                matches!(&error, OutputError::VerificationFailed(reason) if reason.contains("page 1 text differs")),
                "{kind}/{label}: expected text mismatch error, got {error}"
            );
        }
    }
}
