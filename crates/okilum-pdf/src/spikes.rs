//! S1 spikes of the PDF tool design (#3371). Each test asserts the observed
//! PDFium 8125 / pdfium-render 0.9.6 behaviour, recorded in `docs/pdf-tool.md`;
//! a PDFium bump that changes it fails here first.

use crate::fixture;
use crate::*;
use ::core::prelude::v1::test;
use lopdf::{Document, Object};
use pdfium_render::prelude::{
    PdfFormFieldCommon, PdfPageAnnotationType, FPDF_DOCUMENT, FPDF_FILEWRITE,
};
use std::ffi::{c_int, c_ulong, c_void};

/// `FPDF_REMOVE_SECURITY` from `pdfium-render`'s `bindgen/pdfium_8125.rs`.
/// The bindgen module is private, so the value is mirrored here; 3 is
/// `FPDF_REMOVE_SECURITY_DEPRECATED` in 8125 (it was the live value in 6015).
const FPDF_REMOVE_SECURITY: u32 = 4;

#[repr(C)]
struct Sink {
    base: FPDF_FILEWRITE,
    bytes: Vec<u8>,
}

unsafe extern "C" fn write_block(
    this: *mut FPDF_FILEWRITE,
    data: *const c_void,
    size: c_ulong,
) -> c_int {
    // SAFETY: `this` is the first field of a live `Sink` (repr(C)) passed to FPDF_SaveAsCopy.
    let sink = unsafe { &mut *this.cast::<Sink>() };
    let data = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size as usize) };
    sink.bytes.extend_from_slice(data);
    1
}

/// `FPDF_SaveAsCopy(document, flags)` on the engine thread, collected in memory.
fn save_as_copy(engine: &Engine, handle: FPDF_DOCUMENT, flags: u32) -> Option<Vec<u8>> {
    let mut sink = Sink {
        base: FPDF_FILEWRITE {
            version: 1,
            WriteBlock: Some(write_block),
        },
        bytes: Vec::new(),
    };
    let ok = unsafe {
        engine
            .bindings()
            .FPDF_SaveAsCopy(handle, &mut sink.base, flags as _)
    };
    (ok != 0).then_some(sink.bytes)
}

/// Opens through the zeroizing registry path (as the viewer does) and saves a copy.
fn open_and_save(bytes: Vec<u8>, password: Option<&SecretString>, flags: u32) -> Vec<u8> {
    with_engine(move |engine| {
        let (id, _, _) = engine.open_document(bytes, password).unwrap();
        let handle = engine.document_handle(id).unwrap();
        let saved = save_as_copy(engine, handle, flags).expect("FPDF_SaveAsCopy");
        engine.close_document(id);
        saved
    })
    .unwrap()
}

/// Two independent views: the raw `/Encrypt` key anywhere in the file, and lopdf.
fn encrypted(bytes: &[u8]) -> bool {
    let raw = bytes.windows(8).any(|window| window == b"/Encrypt");
    let lopdf = Document::load_mem(bytes).map_or(true, |document| {
        document.was_encrypted() || document.is_encrypted() || document.trailer.has(b"Encrypt")
    });
    assert_eq!(raw, lopdf, "raw scan and lopdf agree on encryption");
    raw
}

fn encrypted_matrix() -> tempfile::TempDir {
    let files = tempfile::tempdir().unwrap();
    let generator = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/qa/make-pdf-fixture.py");
    let python = if cfg!(windows) { "python" } else { "python3" };
    assert!(std::process::Command::new(python)
        .arg(generator)
        .arg("matrix")
        .arg(files.path())
        .status()
        .unwrap()
        .success());
    files
}

/// Spike 2: is the `FPDF_REMOVE_SECURITY` output unencrypted?
#[test]
fn spike_remove_security_writes_an_unencrypted_copy() {
    let files = encrypted_matrix();
    let read = |variant| std::fs::read(files.path().join(format!("{variant}.pdf"))).unwrap();
    let user = SecretString::from("user123");
    for variant in ['a', 'c', 'd', 'e', 'f'] {
        let unlocked = open_and_save(read(variant), Some(&user), FPDF_REMOVE_SECURITY);
        let kept = open_and_save(read(variant), Some(&user), 0);
        eprintln!(
            "SPIKE remove-security {variant}: flag 4 encrypted={} flag 0 encrypted={}",
            encrypted(&unlocked),
            encrypted(&kept)
        );
        assert!(!encrypted(&unlocked), "{variant}: no /Encrypt after flag 4");
        let readback = fixture::assert_readable_everywhere(&unlocked);
        assert_eq!(readback.pages, 3, "{variant}");
        let opened = PdfDocument::open(unlocked, None).unwrap();
        assert!(opened.encryption().is_none(), "{variant}");
        assert_eq!(opened.find_on_page(0, "sample", 10).len(), 1, "{variant}");
        // Control: without the flag, the copy keeps its encryption and still needs the password.
        assert!(encrypted(&kept), "{variant}: flag 0 keeps /Encrypt");
        assert_eq!(
            PdfDocument::open(kept, None).err(),
            Some(OpenError::NeedsPassword),
            "{variant}"
        );
    }
    // Owner-password-only file opened without any password: PDFium drops the
    // restrictions too. The owner-password policy must live in the core.
    let restricted = open_and_save(read('b'), None, FPDF_REMOVE_SECURITY);
    eprintln!(
        "SPIKE remove-security b (owner-only, no password): encrypted={}",
        encrypted(&restricted)
    );
    assert!(!encrypted(&restricted));
    assert!(PdfDocument::open(restricted, None)
        .unwrap()
        .encryption()
        .is_none());
}

fn catalog_has(document: &Document, key: &[u8]) -> bool {
    document.catalog().is_ok_and(|catalog| catalog.has(key))
}

/// Spike 1: does PDFium page import keep AcroForm and outlines?
#[test]
fn spike_page_import_drops_acroform_and_outlines_but_keeps_widgets() {
    let source = fixture::structure();
    let forms = fixture::forms(false);
    let (merged, report) = with_engine(move |engine| {
        let pdfium = engine.pdfium();
        let structure = pdfium.load_pdf_from_byte_vec(source, None).unwrap();
        let form = pdfium.load_pdf_from_byte_vec(forms, None).unwrap();
        let mut merged = pdfium.create_new_pdf().unwrap();
        merged.pages_mut().append(&structure).unwrap();
        merged.pages_mut().append(&form).unwrap();
        let bytes = merged.save_to_bytes().unwrap();
        drop(merged);
        let reopened = pdfium.load_pdf_from_byte_vec(bytes.clone(), None).unwrap();
        let bookmarks = reopened.bookmarks().iter().count();
        let form = reopened.form().is_some();
        let fields = reopened
            .pages()
            .iter()
            .flat_map(|page| {
                page.annotations()
                    .iter()
                    .filter_map(|annotation| annotation.as_form_field().and_then(|f| f.name()))
                    .collect::<Vec<_>>()
            })
            .count();
        let links = reopened
            .pages()
            .get(0)
            .unwrap()
            .annotations()
            .iter()
            .filter(|annotation| annotation.annotation_type() == PdfPageAnnotationType::Link)
            .count();
        (bytes, (bookmarks, form, fields, links))
    })
    .unwrap();
    let document = Document::load_mem(&merged).unwrap();
    let widgets = document
        .objects
        .values()
        .filter_map(|object| object.as_dict().ok())
        .filter(|dict| dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(&b"Widget"[..]))
        .count();
    let (bookmarks, form, fields, links) = report;
    eprintln!(
        "SPIKE import: pages={} /Outlines={} /AcroForm={} widgets={widgets} PDFium bookmarks={bookmarks} form={form} named fields={fields} links={links}",
        document.get_pages().len(),
        catalog_has(&document, b"Outlines"),
        catalog_has(&document, b"AcroForm"),
    );
    fixture::assert_readable_everywhere(&merged);
    assert_eq!(document.get_pages().len(), 5);
    assert!(
        !catalog_has(&document, b"Outlines"),
        "outlines are not imported"
    );
    assert!(
        !catalog_has(&document, b"AcroForm"),
        "AcroForm is not imported"
    );
    assert_eq!(bookmarks, 0);
    assert!(!form);
    // Widget annotations ride along with their pages (13 = 1 structure + 12 form widgets),
    // orphaned from any /AcroForm, so PDFium no longer treats them as form fields.
    assert_eq!(widgets, 13);
    assert_eq!(fields, 0);
    assert_eq!(links, 2, "link annotations survive the import");
}

/// Widget `name`'s normal appearance stream (decoded) and `/V`.
fn name_widget(bytes: &[u8]) -> (Vec<u8>, String) {
    let document = Document::load_mem(bytes).unwrap();
    let widget = document
        .objects
        .values()
        .filter_map(|object| object.as_dict().ok())
        .find(|dict| {
            dict.get(b"T")
                .and_then(Object::as_str)
                .is_ok_and(|t| t == b"name")
        })
        .unwrap();
    let value = widget
        .get(b"V")
        .ok()
        .and_then(|v| lopdf::decode_text_string(v).ok())
        .unwrap_or_default();
    let ap = widget.get(b"AP").unwrap();
    let (_, ap) = document.dereference(ap).unwrap();
    let (_, normal) = document
        .dereference(ap.as_dict().unwrap().get(b"N").unwrap())
        .unwrap();
    let content = normal
        .as_stream()
        .unwrap()
        .decompressed_content()
        .unwrap_or_else(|_| normal.as_stream().unwrap().content.clone());
    (content, value)
}

/// Spike 3: does pdfium-render's `set_value` regenerate the appearance stream?
#[test]
fn spike_set_value_does_not_regenerate_the_appearance() {
    const VALUE: &str = "WWWWWWWWWWWWWWWWWWWW";
    let original = fixture::forms(false);
    let input = original.clone();
    let filled = with_engine(move |engine| {
        let mut document = engine.pdfium().load_pdf_from_byte_vec(input, None).unwrap();
        let mut page = document.pages_mut().get(0).unwrap();
        let annotations = page.annotations_mut();
        let mut set = 0;
        for index in 0..annotations.len() {
            let mut annotation = annotations.get(index).unwrap();
            let Some(field) = annotation.as_form_field_mut() else {
                continue;
            };
            let Some(text) = field.as_text_field_mut() else {
                continue;
            };
            if text.name().as_deref() == Some("name") {
                text.set_value(VALUE).unwrap();
                set += 1;
            }
        }
        assert_eq!(set, 1);
        drop(page);
        document.save_to_bytes().unwrap()
    })
    .unwrap();
    let (before_ap, before_value) = name_widget(&original);
    let (after_ap, after_value) = name_widget(&filled);
    // The field rect [100 700 400 720] at 1 px per point, top-left origin.
    let region = [100, 72, 400, 92];
    let before_ink = fixture::hayro_render(&original, 0, 612)
        .unwrap()
        .ink_in(region);
    let after_ink = fixture::hayro_render(&filled, 0, 612)
        .unwrap()
        .ink_in(region);
    eprintln!(
        "SPIKE set_value: /V {before_value:?} -> {after_value:?}; AP changed={}; hayro ink in field {before_ink} -> {after_ink}; AP after: {}",
        before_ap != after_ap,
        String::from_utf8_lossy(&after_ap)
    );
    assert_eq!(before_value, "Ada");
    assert_eq!(after_value, VALUE, "set_value writes /V");
    assert_eq!(before_ap, after_ap, "the /AP /N stream is untouched");
    assert_eq!(
        before_ink, after_ink,
        "an independent reader still shows the old value"
    );
    fixture::assert_readable_everywhere(&filled);
}
