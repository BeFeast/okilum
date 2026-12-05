//! In-place Replace for page operations (#3410): binding to the read file
//! and revision, refusal of signed or catalog-rich sources before staging,
//! verification of inherited attributes and whole-MediaBox renders before
//! publish, and a byte-identical original on every refusal or cancel.

use super::*;
use crate::fixture;
use crate::output::TestHooks;
use crate::signatures::SignatureFindings;
use crate::{verify_pages, PdfDocument};
use ::core::prelude::v1::test;
use lopdf::dictionary;
use std::fs;
use std::path::Path;

fn none() -> OpControl<'static> {
    OpControl::new()
}

fn service_entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".okilum-"))
        .collect();
    names.sort();
    names
}

fn texts(bytes: &[u8]) -> Vec<String> {
    let document = PdfDocument::open(bytes.to_vec(), None).unwrap();
    (0..document.sizes().len())
        .map(|index| document.page_text(index).unwrap().trim().to_string())
        .collect()
}

fn attrs(bytes: &[u8]) -> Vec<PageAttrs> {
    page_attrs(&Document::load_mem(bytes).unwrap()).unwrap()
}

fn plain(n: usize) -> Vec<u8> {
    let pages: Vec<_> = (0..n)
        .map(|index| (300., 200., [0.2, 1. - index as f32 / 10., 0.9]))
        .collect();
    fixture::pdf(&pages)
}

/// What the shared Form XObject draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    /// A blue block inside the CropBox, a red strip outside it.
    Normal,
    /// Nothing.
    Blank,
    /// The block green instead of blue: the same ink count.
    Recolored,
    /// The strip outside the CropBox green: the visible render is identical.
    OutsideCrop,
}

/// Three pages under an intermediate page-tree node that carries the
/// MediaBox, CropBox, `/Rotate 90` and Resources (a Form XObject `/Fm0`)
/// for them; page 3 overrides `/Rotate 0`.
fn form_pdf(form: Form) -> Vec<u8> {
    let mut w = fixture::Writer::new();
    let catalog = w.reserve();
    let root = w.reserve();
    let node = w.reserve();
    let pages: Vec<usize> = (0..3).map(|_| w.reserve()).collect();
    let helv = w.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let block = if form == Form::Recolored {
        "0.1 0.7 0.2"
    } else {
        "0.1 0.2 0.85"
    };
    let strip = if form == Form::OutsideCrop {
        "0.1 0.7 0.2"
    } else {
        "0.85 0.1 0.1"
    };
    let drawing = if form == Form::Blank {
        String::new()
    } else {
        format!("{block} rg 120 60 200 120 re f {strip} rg 0 0 40 300 re f")
    };
    let xobject = w.stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 400 300]",
        drawing.as_bytes(),
    );
    for (index, &page) in pages.iter().enumerate() {
        let content = w.stream(
            "",
            format!(
                "q /Fm0 Do Q BT /F1 18 Tf 0 0 0 rg 140 230 Td (Page {}) Tj ET",
                index + 1
            )
            .as_bytes(),
        );
        let own = if index == 2 { "/Rotate 0" } else { "" };
        w.set(
            page,
            format!("<< /Type /Page /Parent {node} 0 R {own} /Contents {content} 0 R >>"),
        );
    }
    let kids: Vec<String> = pages.iter().map(|page| format!("{page} 0 R")).collect();
    w.set(
        node,
        format!(
            "<< /Type /Pages /Parent {root} 0 R /Kids [{}] /Count 3 \
             /MediaBox [0 0 400 300] /CropBox [60 0 400 300] /Rotate 90 \
             /Resources << /Font << /F1 {helv} 0 R >> /XObject << /Fm0 {xobject} 0 R >> >> >>",
            kids.join(" ")
        ),
    );
    w.set(
        root,
        format!("<< /Type /Pages /Kids [{node} 0 R] /Count 3 >>"),
    );
    w.set(catalog, format!("<< /Type /Catalog /Pages {root} 0 R >>"));
    w.finish(catalog)
}

/// `n` pages; page 1 links to page `target` (1-based) with an explicit
/// destination.
fn linked(n: usize, target: usize) -> Vec<u8> {
    let mut w = fixture::Writer::new();
    let catalog = w.reserve();
    let root = w.reserve();
    let pages: Vec<usize> = (0..n).map(|_| w.reserve()).collect();
    let helv = w.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let link = w.add(format!(
        "<< /Type /Annot /Subtype /Link /Rect [0 0 80 80] /Border [0 0 0] /Dest [{} 0 R /Fit] >>",
        pages[target - 1]
    ));
    for (index, &page) in pages.iter().enumerate() {
        let content = w.stream(
            "",
            format!(
                "0.9 0.8 0.2 rg 100 100 100 50 re f BT /F1 18 Tf 0 0 0 rg 36 150 Td (Page {}) Tj ET",
                index + 1
            )
            .as_bytes(),
        );
        let annots = if index == 0 {
            format!("/Annots [{link} 0 R]")
        } else {
            String::new()
        };
        w.set(
            page,
            format!(
                "<< /Type /Page /Parent {root} 0 R /MediaBox [0 0 300 200] {annots} \
                 /Resources << /Font << /F1 {helv} 0 R >> >> /Contents {content} 0 R >>"
            ),
        );
    }
    let kids: Vec<String> = pages.iter().map(|page| format!("{page} 0 R")).collect();
    w.set(
        root,
        format!("<< /Type /Pages /Kids [{}] /Count {n} >>", kids.join(" ")),
    );
    w.set(catalog, format!("<< /Type /Catalog /Pages {root} 0 R >>"));
    w.finish(catalog)
}

fn link_count(bytes: &[u8], page: u32) -> usize {
    let document = Document::load_mem(bytes).unwrap();
    let page = document
        .get_dictionary(document.get_pages()[&page])
        .unwrap();
    match page.get(b"Annots") {
        Ok(annots) => resolve(&document, annots)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .filter(|annot| {
                resolve(&document, annot)
                    .and_then(|a| a.as_dict().ok())
                    .and_then(|a| a.get(b"Subtype").ok())
                    .is_some_and(|s| s.as_name().ok() == Some(&b"Link"[..]))
            })
            .count(),
        Err(_) => 0,
    }
}

fn write_source(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

// ---- Publication and verification ----

#[test]
fn replace_keeps_inherited_attributes_and_retains_the_original_as_backup() {
    let dir = tempfile::tempdir().unwrap();
    let original = form_pdf(Form::Normal);
    let path = write_source(dir.path(), "inherited.pdf", &original);
    let source_attrs = attrs(&original);
    assert_eq!(
        source_attrs.iter().map(|a| a.rotate).collect::<Vec<_>>(),
        [90, 90, 0]
    );
    assert!(source_attrs.iter().all(|a| a.resources));

    // Rotate page 1, then reorder, then delete, rebinding after each.
    let steps = [
        PageEdit::Rotate(vec![0], Rotation::Clockwise90),
        PageEdit::Reorder(vec![2, 0, 1]),
        PageEdit::Delete(vec![1]),
    ];
    let expected_texts: [&[&str]; 3] = [
        &["Page 1", "Page 2", "Page 3"],
        &["Page 3", "Page 1", "Page 2"],
        &["Page 3", "Page 2"],
    ];
    let expected_rotations: [&[u16]; 3] = [&[180, 90, 0], &[0, 180, 90], &[0, 90]];
    let mut before = original.clone();
    for ((edit, want_texts), want_rotations) in
        steps.iter().zip(expected_texts).zip(expected_rotations)
    {
        let source = BoundSource::read(&path).unwrap();
        assert_eq!(source.bytes(), before.as_slice());
        let plan = prepare_replace(&source, edit, &mut none()).unwrap();
        assert!(plan.output().dropped.is_empty(), "{edit:?}");
        let published = plan.replace(&mut none()).unwrap();
        assert_eq!(published.path, path);
        let after = fs::read(&path).unwrap();
        assert_eq!(texts(&after), want_texts, "{edit:?}");
        let got = attrs(&after);
        assert_eq!(
            got.iter().map(|a| a.rotate).collect::<Vec<_>>(),
            want_rotations,
            "{edit:?}"
        );
        for a in &got {
            assert_eq!(a.media, [0., 0., 400., 300.], "{edit:?}");
            assert_eq!(a.crop, [60., 0., 400., 300.], "{edit:?}");
            assert!(a.resources, "{edit:?}");
        }
        fixture::assert_readable_everywhere(&after);
        let backup = published.displaced_backup.expect("a retained backup");
        assert_eq!(fs::read(&backup).unwrap(), before, "{edit:?}");
        // Unix keeps the displaced inode inside a `.okilum-save-*` folder.
        let top = dir.path().join(
            backup
                .strip_prefix(dir.path())
                .unwrap()
                .components()
                .next()
                .unwrap(),
        );
        if top.is_dir() {
            fs::remove_dir_all(&top).unwrap();
        } else {
            fs::remove_file(&top).unwrap();
        }
        assert!(service_entries(dir.path()).is_empty());
        before = after;
    }
}

/// An output whose shared Form XObject turned blank, changed with the same
/// ink, or changed only outside the CropBox is refused before publish. The
/// controls show the S3 page check alone passes the last two.
#[test]
fn changed_form_xobjects_are_refused_before_publish() {
    for form in [Form::Blank, Form::Recolored, Form::OutsideCrop] {
        let dir = tempfile::tempdir().unwrap();
        let original = form_pdf(Form::Normal);
        let path = write_source(dir.path(), "form.pdf", &original);
        let source = BoundSource::read(&path).unwrap();
        let mut plan =
            prepare_replace(&source, &PageEdit::Reorder(vec![1, 0, 2]), &mut none()).unwrap();
        let tampered = reorder(form_pdf(form), &[1, 0, 2], &mut none()).unwrap();
        let page_check = verify_pages(
            &PdfDocument::open(tampered.bytes.clone(), None).unwrap(),
            &plan.output.pages,
        );
        if form == Form::Blank {
            assert!(page_check.is_err(), "{form:?}: ink catches a blank page");
        } else {
            page_check.unwrap_or_else(|e| panic!("{form:?}: control, S3 check passes: {e}"));
        }
        plan.output.bytes = tampered.bytes;
        let error = plan.replace(&mut none()).unwrap_err();
        assert!(
            matches!(
                &error,
                ReplaceError::Output(OutputError::VerificationFailed(_))
            ),
            "{form:?}: {error:?}"
        );
        assert_eq!(fs::read(&path).unwrap(), original, "{form:?}");
        assert!(service_entries(dir.path()).is_empty(), "{form:?}");
    }
}

/// The attribute check itself: a lost inherited CropBox or Rotate fails.
#[test]
fn lost_inherited_boxes_fail_the_attribute_check() {
    let original = form_pdf(Form::Normal);
    let dir = tempfile::tempdir().unwrap();
    let path = write_source(dir.path(), "boxes.pdf", &original);
    let source = BoundSource::read(&path).unwrap();
    let plan = prepare_replace(&source, &PageEdit::Reorder(vec![0, 1, 2]), &mut none()).unwrap();
    // The same pages with the node's CropBox and Rotate dropped.
    let mut document = Document::load_mem(&original).unwrap();
    for object in document.objects.values_mut() {
        if let Ok(dict) = object.as_dict_mut() {
            if dict.get(b"Kids").is_ok() {
                dict.remove(b"CropBox");
                dict.remove(b"Rotate");
            }
        }
    }
    let mut stripped = Vec::new();
    document.save_to(&mut stripped).unwrap();
    let error = verify_attrs_and_renders(&stripped, &plan.expected, None).unwrap_err();
    assert!(error.contains("CropBox"), "{error}");
    verify_attrs_and_renders(&plan.output.bytes, &plan.expected, None).unwrap();
}

// ---- Links ----

#[test]
fn local_links_are_remapped_or_removed_with_their_target() {
    let dir = tempfile::tempdir().unwrap();
    // Within one chunk: the link follows its page.
    let path = write_source(dir.path(), "near.pdf", &linked(3, 3));
    let source = BoundSource::read(&path).unwrap();
    let plan = prepare_replace(&source, &PageEdit::Reorder(vec![2, 0, 1]), &mut none()).unwrap();
    assert_eq!(plan.output().dropped.internal_links, 0);
    plan.replace(&mut none()).unwrap();
    assert_eq!(link_count(&fs::read(&path).unwrap(), 2), 1);

    // Target page deleted: the link is removed and reported.
    let n = IMPORT_CHUNK_PAGES + 8;
    let path = write_source(dir.path(), "removed.pdf", &linked(n, n));
    let source = BoundSource::read(&path).unwrap();
    let plan = prepare_replace(&source, &PageEdit::Delete(vec![n - 1]), &mut none()).unwrap();
    assert_eq!(plan.output().dropped.internal_links, 1);
    assert_eq!(plan.output().dropped.unmapped_links, 0);
    plan.replace(&mut none()).unwrap();
    let after = fs::read(&path).unwrap();
    assert_eq!(texts(&after).len(), n - 1);
    assert_eq!(link_count(&after, 1), 0);
}

#[test]
fn replace_relinks_cross_chunk_cycle() {
    let dir = tempfile::tempdir().unwrap();
    let n = IMPORT_CHUNK_PAGES + 2;
    let mut fixture = Document::load_mem(&linked(n, n)).unwrap();
    let before = fixture.get_pages();
    let back_to_first = fixture.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Link",
        "Rect" => vec![0.into(), 0.into(), 80.into(), 80.into()],
        "Border" => vec![0.into(), 0.into(), 0.into()],
        "Dest" => vec![Object::Reference(before[&1]), Object::Name(b"Fit".to_vec())],
    });
    fixture
        .get_dictionary_mut(before[&(n as u32)])
        .unwrap()
        .set("Annots", vec![Object::Reference(back_to_first)]);
    let mut bytes = Vec::new();
    fixture.save_to(&mut bytes).unwrap();
    let path = write_source(dir.path(), "cross-chunk.pdf", &bytes);
    let source = BoundSource::read(&path).unwrap();
    let mut order: Vec<_> = (0..n).collect();
    order.swap(n - 2, n - 1);
    let plan = prepare_replace(&source, &PageEdit::Reorder(order), &mut none()).unwrap();
    assert!(plan.output().dropped.is_empty());
    plan.replace(&mut none()).unwrap();
    let doc = Document::load(&path).unwrap();
    let pages = doc.get_pages();
    let last = n as u32 - 1;
    for (from, to) in [(1, last), (last, 1)] {
        let page = doc.get_dictionary(pages[&from]).unwrap();
        let annots = value(&doc, page, b"Annots").unwrap().as_array().unwrap();
        let link = resolve(&doc, &annots[0]).unwrap().as_dict().unwrap();
        let dest = value(&doc, link, b"Dest").unwrap().as_array().unwrap();
        assert_eq!(dest[0].as_reference().unwrap(), pages[&to]);
    }
}

// ---- Signatures and usage rights ----

/// A PDF whose listed objects sit in one uncompressed object stream,
/// indexed by a cross-reference stream.
fn packed_pdf(plain: &[(usize, String)], packed: &[(usize, String)], root: usize) -> Vec<u8> {
    enum Entry {
        Free,
        At(usize),
        In(usize),
    }
    let total = plain.len() + packed.len();
    let stm = total + 1;
    let xref = total + 2;
    let mut entries: Vec<Entry> = (0..=xref).map(|_| Entry::Free).collect();
    let mut out = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    for (id, body) in plain {
        entries[*id] = Entry::At(out.len());
        out.extend_from_slice(format!("{id} 0 obj\n{body}\nendobj\n").as_bytes());
    }
    let (mut header, mut data) = (String::new(), String::new());
    for (k, (id, body)) in packed.iter().enumerate() {
        header.push_str(&format!("{id} {} ", data.len()));
        data.push_str(body);
        data.push('\n');
        entries[*id] = Entry::In(k);
    }
    let content = format!("{header}{data}");
    entries[stm] = Entry::At(out.len());
    out.extend_from_slice(
        format!(
            "{stm} 0 obj\n<< /Type /ObjStm /N {} /First {} /Length {} >>\nstream\n{content}\nendstream\nendobj\n",
            packed.len(),
            header.len(),
            content.len()
        )
        .as_bytes(),
    );
    let at = out.len();
    entries[xref] = Entry::At(at);
    let mut rows = Vec::new();
    for entry in &entries {
        let (kind, a, b) = match *entry {
            Entry::Free => (0u8, 0u32, 0xFFFFu16),
            Entry::At(offset) => (1, offset as u32, 0),
            Entry::In(index) => (2, stm as u32, index as u16),
        };
        rows.push(kind);
        rows.extend_from_slice(&a.to_be_bytes());
        rows.extend_from_slice(&b.to_be_bytes());
    }
    out.extend_from_slice(
        format!(
            "{xref} 0 obj\n<< /Type /XRef /Size {} /W [1 4 2] /Root {root} 0 R /Length {} >>\nstream\n",
            xref + 1,
            rows.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&rows);
    out.extend_from_slice(format!("\nendstream\nendobj\nstartxref\n{at}\n%%EOF\n").as_bytes());
    out
}

/// One page whose signature field `Sigs` has a signed kid `A`, with every
/// signature name escaped (`/F#54 /S#69g`, `/T#79pe /S#69g`) and no
/// `/ByteRange`, so only decoded names reveal it. `packed` moves the form
/// objects into a compressed-object stream.
fn nested_escaped_signature(packed: bool) -> Vec<u8> {
    let (catalog, pages, page, helv, content, acroform, parent, kid, value) =
        (1, 2, 3, 4, 5, 6, 7, 8, 9);
    let stream = "BT /F1 24 Tf 36 36 Td (Signed page) Tj ET";
    let plain = vec![
        (
            catalog,
            format!("<< /Type /Catalog /Pages {pages} 0 R /AcroForm {acroform} 0 R >>"),
        ),
        (
            pages,
            format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"),
        ),
        (
            page,
            format!(
                "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 300 200] \
                 /Resources << /Font << /F1 {helv} 0 R >> >> /Contents {content} 0 R \
                 /Annots [{kid} 0 R] >>"
            ),
        ),
        (
            helv,
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ),
        (
            content,
            format!(
                "<< /Length {} >>\nstream\n{stream}\nendstream",
                stream.len()
            ),
        ),
    ];
    let form = vec![
        (acroform, format!("<< /Fields [{parent} 0 R] >>")),
        (
            parent,
            format!("<< /F#54 /S#69g /T (Sigs) /Kids [{kid} 0 R] >>"),
        ),
        (
            kid,
            format!(
                "<< /Type /Annot /Subtype /Widget /Parent {parent} 0 R /T (A) \
                 /Rect [0 0 0 0] /P {page} 0 R /V {value} 0 R >>"
            ),
        ),
        (
            value,
            "<< /T#79pe /S#69g /Filter /Adobe.PPKLite /Contents <00> >>".to_string(),
        ),
    ];
    if packed {
        packed_pdf(&plain, &form, catalog)
    } else {
        let mut w = fixture::Writer::new();
        for (_, body) in plain.iter().chain(&form) {
            w.add(body.clone());
        }
        w.finish(catalog)
    }
}

/// A plain page plus catalog `/Perms` holding `key` (DocMDP, UR3).
fn with_perms(key: &str) -> Vec<u8> {
    let mut document = Document::load_mem(&plain(1)).unwrap();
    let mut sig = lopdf::Dictionary::new();
    sig.set("Type", Object::Name(b"Sig".to_vec()));
    let sig = document.add_object(sig);
    let mut perms = lopdf::Dictionary::new();
    perms.set(key, Object::Reference(sig));
    let root = document
        .trailer
        .get(b"Root")
        .unwrap()
        .as_reference()
        .unwrap();
    document
        .get_object_mut(root)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("Perms", Object::Dictionary(perms));
    let mut out = Vec::new();
    document.save_to(&mut out).unwrap();
    out
}

/// A plain file plus one unreferenced signature value.
fn orphan_signature_value() -> Vec<u8> {
    let mut document = Document::load_mem(&plain(1)).unwrap();
    let mut sig = lopdf::Dictionary::new();
    sig.set("Type", Object::Name(b"Sig".to_vec()));
    sig.set("ByteRange", Object::Array(vec![Object::Integer(0); 4]));
    document.add_object(sig);
    let mut out = Vec::new();
    document.save_to(&mut out).unwrap();
    out
}

#[test]
fn signature_scan_finds_nested_escaped_and_packed_signatures() {
    let nested = SignatureFindings {
        signature_fields: 1,
        signed_fields: 1,
        signature_values: 1,
        ..SignatureFindings::default()
    };
    for packed in [false, true] {
        let bytes = nested_escaped_signature(packed);
        // Both readers open the fixture.
        assert_eq!(
            PdfDocument::open(bytes.clone(), None)
                .unwrap()
                .sizes()
                .len(),
            1
        );
        assert_eq!(
            scan_signatures(&bytes),
            SignatureScan::Signed(nested.clone()),
            "packed={packed}"
        );
    }
    let fixture_signed = scan_signatures(&fixture::signed());
    assert!(
        matches!(&fixture_signed, SignatureScan::Signed(f) if f.signed_fields == 1 && f.sig_flags == 3),
        "{fixture_signed:?}"
    );
    let doc_mdp = scan_signatures(&with_perms("DocMDP"));
    assert!(
        matches!(&doc_mdp, SignatureScan::Signed(f) if f.doc_mdp && !f.usage_rights),
        "{doc_mdp:?}"
    );
    let ur3 = scan_signatures(&with_perms("UR3"));
    assert!(
        matches!(&ur3, SignatureScan::Signed(f) if f.usage_rights && !f.doc_mdp),
        "{ur3:?}"
    );
    assert!(matches!(
        scan_signatures(&orphan_signature_value()),
        SignatureScan::Signed(SignatureFindings {
            signature_values: 1,
            ..
        })
    ));
    assert!(matches!(
        scan_signatures(b"not a pdf"),
        SignatureScan::Uncertain(_)
    ));
    // Controls: plain and inherited sources are clean.
    assert_eq!(scan_signatures(&plain(2)), SignatureScan::Clean);
    assert_eq!(
        scan_signatures(&form_pdf(Form::Normal)),
        SignatureScan::Clean
    );
}

#[test]
fn signed_or_uncertain_sources_are_refused_before_staging() {
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("fixture-signed", fixture::signed()),
        ("nested-escaped", nested_escaped_signature(false)),
        ("nested-escaped-packed", nested_escaped_signature(true)),
        ("docmdp", with_perms("DocMDP")),
        ("ur3", with_perms("UR3")),
        ("orphan-value", orphan_signature_value()),
        ("unreadable", b"%PDF-1.7\nnot really a pdf\n".to_vec()),
    ];
    for (label, bytes) in cases {
        let dir = tempfile::tempdir().unwrap();
        let path = write_source(dir.path(), "signed.pdf", &bytes);
        let source = BoundSource::read(&path).unwrap();
        for edit in [
            PageEdit::Rotate(vec![0], Rotation::Clockwise90),
            PageEdit::Reorder(vec![0]),
        ] {
            let error = prepare_replace(&source, &edit, &mut none()).unwrap_err();
            assert!(
                matches!(&error, ReplaceError::Refused(ReplaceRefusal::Signatures(_))),
                "{label}: {error:?}"
            );
        }
        assert_eq!(fs::read(&path).unwrap(), bytes, "{label}");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "{label}");
    }
}

// ---- Catalog data ----

/// A retained bookmark and a removed bookmark share the same outline list.
fn catalog_with_navigation() -> Vec<u8> {
    let mut doc = Document::load_mem(&linked(3, 3)).unwrap();
    let pages = doc.get_pages();
    let first_page = doc.get_dictionary(pages[&1]).unwrap();
    let annots = first_page.get(b"Annots").unwrap().as_array().unwrap();
    let link = annots[0].as_reference().unwrap();
    doc.get_dictionary_mut(link)
        .unwrap()
        .set("Dest", Object::string_literal("keep"));
    let dest = |page| Object::Array(vec![pages[&page].into(), Object::Name(b"Fit".to_vec())]);
    let embedded = doc.add_object(lopdf::Stream::new(
        dictionary! { "Type" => "EmbeddedFile" },
        b"embedded payload".to_vec(),
    ));
    let spec = doc.add_object(dictionary! {
        "Type" => "Filespec", "F" => Object::string_literal("data.txt"),
        "EF" => dictionary! { "F" => embedded },
    });
    let metadata = doc.add_object(lopdf::Stream::new(
        dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
        b"<record>source</record>".to_vec(),
    ));
    let outline = doc.new_object_id();
    let first = doc.new_object_id();
    let second = doc.new_object_id();
    doc.set_object(
        outline,
        dictionary! {
            "Type" => "Outlines", "First" => first, "Last" => second, "Count" => 2,
        },
    );
    doc.set_object(
        first,
        dictionary! {
            "Title" => Object::string_literal("Keep"), "Next" => second, "Parent" => outline,
            "Dest" => Object::string_literal("keep"),
        },
    );
    doc.set_object(second, dictionary! {
        "Title" => Object::string_literal("Remove target"), "Prev" => first, "Parent" => outline,
        "A" => dictionary! { "S" => "GoTo", "D" => dest(2) },
    });
    let node = doc.add_object(dictionary! {
        "Names" => vec![Object::string_literal("keep"), dest(3), Object::string_literal("remove"), dest(2)],
        "Limits" => vec![Object::string_literal("keep"), Object::string_literal("remove")],
    });
    let catalog = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
    let catalog = doc.get_dictionary_mut(catalog).unwrap();
    catalog.set("Names", dictionary! {
        "Dests" => dictionary! { "Kids" => vec![Object::Reference(node)] },
        "EmbeddedFiles" => dictionary! { "Names" => vec![Object::string_literal("data.txt"), spec.into()] },
    });
    catalog.set("Dests", dictionary! { "legacy" => dest(3) });
    catalog.set("Outlines", outline);
    catalog.set("Metadata", metadata);
    catalog.set("Lang", Object::string_literal("en"));
    catalog.set("Version", Object::Name(b"1.7".to_vec()));
    catalog.set("ViewerPreferences", dictionary! { "HideToolbar" => true });
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

#[test]
fn replace_keeps_catalog_assets_and_remaps_navigation() {
    let dir = tempfile::tempdir().unwrap();
    let original = catalog_with_navigation();
    let path = write_source(dir.path(), "catalog.pdf", &original);
    for (edit, keep, removed) in [
        (PageEdit::Reorder(vec![2, 0, 1]), 1, false),
        (PageEdit::Delete(vec![2]), 1, true),
    ] {
        let source = BoundSource::read(&path).unwrap();
        let plan = prepare_replace(&source, &edit, &mut none()).unwrap();
        assert!(plan.output().dropped.is_empty());
        let result = plan.replace(&mut none()).unwrap();
        assert_eq!(
            fs::read(result.displaced_backup.unwrap()).unwrap(),
            source.bytes()
        );
        let doc = Document::load(&path).unwrap();
        let catalog = doc.catalog().unwrap();
        let dict = |dict, key: &[u8]| value(&doc, dict, key).unwrap().as_dict().unwrap();
        assert_eq!(catalog.get(b"Lang").unwrap().as_str().unwrap(), b"en");
        assert_eq!(catalog.get(b"Version").unwrap().as_name().unwrap(), b"1.7");
        assert_eq!(link_count(&fs::read(&path).unwrap(), 2), 1);
        assert_eq!(
            dict(catalog, b"ViewerPreferences")
                .get(b"HideToolbar")
                .unwrap()
                .to_owned(),
            Object::Boolean(true)
        );
        assert_eq!(
            value(&doc, catalog, b"Metadata")
                .unwrap()
                .as_stream()
                .unwrap()
                .content,
            b"<record>source</record>"
        );
        let names = dict(catalog, b"Names");
        let files = dict(names, b"EmbeddedFiles")
            .get(b"Names")
            .unwrap()
            .as_array()
            .unwrap();
        let filespec = resolve(&doc, &files[1]).unwrap().as_dict().unwrap();
        let stream = value(&doc, dict(filespec, b"EF"), b"F")
            .unwrap()
            .as_stream()
            .unwrap();
        assert_eq!(stream.content, b"embedded payload");
        let dests = dict(names, b"Dests");
        let kids = dests.get(b"Kids").unwrap().as_array().unwrap();
        let leaf = resolve(&doc, &kids[0]).unwrap().as_dict().unwrap();
        let pairs = leaf.get(b"Names").unwrap().as_array().unwrap();
        assert_eq!(pairs.len(), if removed { 2 } else { 4 });
        assert_eq!(pairs[0].as_str().unwrap(), b"keep");
        assert_eq!(
            pairs[1].as_array().unwrap()[0].as_reference().unwrap(),
            doc.get_pages()[&keep]
        );
        assert_eq!(
            dict(catalog, b"Dests")
                .get(b"legacy")
                .unwrap()
                .as_array()
                .unwrap()[0]
                .as_reference()
                .unwrap(),
            doc.get_pages()[&keep]
        );
        let outline = dict(catalog, b"Outlines");
        let first = dict(outline, b"First");
        assert_eq!(first.get(b"Dest").unwrap().as_str().unwrap(), b"keep");
        let second = dict(first, b"Next");
        assert_eq!(
            second.get(b"Title").unwrap().as_str().unwrap(),
            b"Remove target"
        );
        if removed {
            assert!(second.get(b"A").is_err());
            assert_eq!(
                leaf.get(b"Limits").unwrap().as_array().unwrap()[1]
                    .as_str()
                    .unwrap(),
                b"keep"
            );
        } else {
            assert_eq!(
                dict(second, b"A").get(b"D").unwrap().as_array().unwrap()[0]
                    .as_reference()
                    .unwrap(),
                doc.get_pages()[&3]
            );
        }
    }
}

#[test]
fn replace_keeps_layers_alongside_catalog_assets() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = crate::page_tests::layered("/OFF [{ocg} 0 R]", true, "/Version /1.7");
    let original = Document::load_mem(&bytes).unwrap();
    let path = write_source(dir.path(), "layered.pdf", &bytes);
    let source = BoundSource::read(&path).unwrap();
    let plan = prepare_replace(
        &source,
        &PageEdit::Rotate(vec![0], Rotation::Clockwise90),
        &mut none(),
    )
    .unwrap();
    plan.replace(&mut none()).unwrap();
    let result = Document::load(&path).unwrap();
    let check = |doc: &Document| {
        let catalog = doc.catalog().unwrap();
        let props = value(doc, catalog, b"OCProperties")
            .unwrap()
            .as_dict()
            .unwrap();
        let defaults = value(doc, props, b"D").unwrap().as_dict().unwrap();
        let groups = value(doc, props, b"OCGs").unwrap().as_array().unwrap();
        let off = value(doc, defaults, b"OFF").unwrap().as_array().unwrap();
        assert_eq!(groups, off);
        assert_eq!(groups.len(), 1);
        let group = resolve(doc, &groups[0]).unwrap().as_dict().unwrap();
        assert_eq!(
            group.get(b"Name").unwrap().as_str().unwrap(),
            b"Draft stamp"
        );
    };
    check(&original);
    check(&result);
}

fn with_outline_action(base: &[u8], action: Object) -> Vec<u8> {
    let mut doc = Document::load_mem(base).unwrap();
    let root = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
    let outline_root = doc.new_object_id();
    let item = doc.add_object(dictionary! {
        "Title" => Object::string_literal("Action bookmark"),
        "Parent" => Object::Reference(outline_root),
        "A" => action,
    });
    doc.objects.insert(
        outline_root,
        Object::Dictionary(dictionary! {
            "Type" => "Outlines",
            "First" => Object::Reference(item),
            "Last" => Object::Reference(item),
            "Count" => 1,
        }),
    );
    doc.get_object_mut(root)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("Outlines", Object::Reference(outline_root));
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

#[test]
fn replace_refuses_set_ocg_state_outline_in_layered_pdf() {
    let dir = tempfile::tempdir().unwrap();
    let layered = crate::page_tests::layered("/OFF [{ocg} 0 R]", true, "/Version /1.7");
    let parsed = Document::load_mem(&layered).unwrap();
    let catalog = parsed.catalog().unwrap();
    let props = value(&parsed, catalog, b"OCProperties")
        .unwrap()
        .as_dict()
        .unwrap();
    let ocg = value(&parsed, props, b"OCGs").unwrap().as_array().unwrap()[0]
        .as_reference()
        .unwrap();
    let bytes = with_outline_action(
        &layered,
        Object::Dictionary(dictionary! {
            "Type" => "Action",
            "S" => "SetOCGState",
            "State" => vec![Object::Name(b"OFF".to_vec()), Object::Reference(ocg)],
        }),
    );
    let path = write_source(dir.path(), "layered-ocg-outline.pdf", &bytes);
    let source = BoundSource::read(&path).unwrap();
    let error = prepare_replace(
        &source,
        &PageEdit::Rotate(vec![0], Rotation::Clockwise90),
        &mut none(),
    )
    .unwrap_err();
    match error {
        ReplaceError::Refused(ReplaceRefusal::CatalogData(keys)) => {
            assert_eq!(keys, vec!["Outlines"]);
        }
        other => panic!("expected Outlines refusal, got {other:?}"),
    }
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn replace_refuses_unsupported_outline_actions_and_next_chains() {
    let base = plain(2);
    let parsed = Document::load_mem(&base).unwrap();
    let page1 = parsed.get_pages()[&1];

    // Cyclic /Next action chain: action -> /Next -> action.
    let cyclic_bytes = {
        let mut doc = Document::load_mem(&base).unwrap();
        let root = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
        let action_id = doc.new_object_id();
        doc.objects.insert(
            action_id,
            Object::Dictionary(dictionary! {
                "S" => "URI",
                "URI" => Object::string_literal("https://example.com"),
                "Next" => Object::Reference(action_id),
            }),
        );
        let outline_root = doc.new_object_id();
        let item = doc.add_object(dictionary! {
            "Title" => Object::string_literal("Cyclic"),
            "Parent" => Object::Reference(outline_root),
            "A" => Object::Reference(action_id),
        });
        doc.objects.insert(
            outline_root,
            Object::Dictionary(dictionary! {
                "Type" => "Outlines",
                "First" => Object::Reference(item),
                "Last" => Object::Reference(item),
                "Count" => 1,
            }),
        );
        doc.get_object_mut(root)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Outlines", Object::Reference(outline_root));
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        out
    };

    let cases: Vec<(&str, Vec<u8>)> = vec![
        (
            "javascript",
            with_outline_action(
                &base,
                Object::Dictionary(dictionary! {
                    "S" => "JavaScript",
                    "JS" => Object::string_literal("app.alert('hi')"),
                }),
            ),
        ),
        (
            "gotoe",
            with_outline_action(
                &base,
                Object::Dictionary(dictionary! {
                    "S" => "GoToE",
                    "D" => vec![Object::Integer(0), Object::Name(b"Fit".to_vec())],
                }),
            ),
        ),
        (
            "hide",
            with_outline_action(
                &base,
                Object::Dictionary(dictionary! {
                    "S" => "Hide",
                    "T" => Object::string_literal("field1"),
                }),
            ),
        ),
        (
            "uri-next-javascript",
            with_outline_action(
                &base,
                Object::Dictionary(dictionary! {
                    "S" => "URI",
                    "URI" => Object::string_literal("https://example.com"),
                    "Next" => Object::Dictionary(dictionary! {
                        "S" => "JavaScript",
                        "JS" => Object::string_literal("1"),
                    }),
                }),
            ),
        ),
        (
            "uri-next-array-goto",
            with_outline_action(
                &base,
                Object::Dictionary(dictionary! {
                    "S" => "URI",
                    "URI" => Object::string_literal("https://example.com"),
                    "Next" => vec![Object::Dictionary(dictionary! {
                        "S" => "GoTo",
                        "D" => vec![Object::Reference(page1), Object::Name(b"Fit".to_vec())],
                    })],
                }),
            ),
        ),
        ("uri-next-cycle", cyclic_bytes),
    ];

    for (label, bytes) in cases {
        let dir = tempfile::tempdir().unwrap();
        let path = write_source(dir.path(), "action.pdf", &bytes);
        let source = BoundSource::read(&path).unwrap();
        let error =
            prepare_replace(&source, &PageEdit::Reorder(vec![1, 0]), &mut none()).unwrap_err();
        match error {
            ReplaceError::Refused(ReplaceRefusal::CatalogData(keys)) => {
                assert_eq!(keys, vec!["Outlines"], "{label}");
            }
            other => panic!("{label}: expected Outlines refusal, got {other:?}"),
        }
        assert_eq!(fs::read(&path).unwrap(), bytes, "{label}");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "{label}");
    }
}

#[test]
fn replace_keeps_stateless_outline_actions_and_next_chains() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = with_outline_action(
        &plain(2),
        Object::Dictionary(dictionary! {
            "S" => "URI",
            "URI" => Object::string_literal("https://example.com"),
            "Next" => Object::Dictionary(dictionary! {
                "S" => "Named",
                "N" => "NextPage",
            }),
        }),
    );
    let path = write_source(dir.path(), "uri-outline.pdf", &bytes);
    let source = BoundSource::read(&path).unwrap();
    let plan = prepare_replace(&source, &PageEdit::Reorder(vec![1, 0]), &mut none()).unwrap();
    plan.replace(&mut none()).unwrap();
    let result = Document::load(&path).unwrap();
    let catalog = result.catalog().unwrap();
    let outlines = value(&result, catalog, b"Outlines")
        .unwrap()
        .as_dict()
        .unwrap();
    let first = value(&result, outlines, b"First")
        .unwrap()
        .as_dict()
        .unwrap();
    let action = value(&result, first, b"A").unwrap().as_dict().unwrap();
    assert_eq!(action.get(b"S").unwrap().as_name().unwrap(), b"URI");
    assert_eq!(
        action.get(b"URI").unwrap().as_str().unwrap(),
        b"https://example.com"
    );
    let next = value(&result, action, b"Next").unwrap().as_dict().unwrap();
    assert_eq!(next.get(b"S").unwrap().as_name().unwrap(), b"Named");
    assert_eq!(next.get(b"N").unwrap().as_name().unwrap(), b"NextPage");
}

#[test]
fn strict_copier_refuses_unmapped_ocg_and_ocmd() {
    let layered = crate::page_tests::layered("/OFF [{ocg} 0 R]", true, "/Version /1.7");
    let parsed = Document::load_mem(&layered).unwrap();
    let catalog = parsed.catalog().unwrap();
    let props = value(&parsed, catalog, b"OCProperties")
        .unwrap()
        .as_dict()
        .unwrap();
    let ocg = value(&parsed, props, b"OCGs").unwrap().as_array().unwrap()[0]
        .as_reference()
        .unwrap();

    // Case 1: outline with allowed URI action smuggling a reference to an /OCG.
    let ocg_bytes = with_outline_action(
        &layered,
        Object::Dictionary(dictionary! {
            "S" => "URI",
            "URI" => Object::string_literal("https://example.com"),
            "Extra" => Object::Reference(ocg),
        }),
    );
    // Case 2: outline with allowed URI action smuggling an /OCMD dictionary.
    let ocmd_bytes = with_outline_action(
        &layered,
        Object::Dictionary(dictionary! {
            "S" => "URI",
            "URI" => Object::string_literal("https://example.com"),
            "Extra" => Object::Dictionary(dictionary! {
                "Type" => "OCMD",
                "OCGs" => vec![Object::Reference(ocg)],
            }),
        }),
    );

    for (label, bytes) in [("ocg", ocg_bytes), ("ocmd", ocmd_bytes)] {
        let dir = tempfile::tempdir().unwrap();
        let path = write_source(dir.path(), "smuggled-oc.pdf", &bytes);
        let source = BoundSource::read(&path).unwrap();
        let error = prepare_replace(
            &source,
            &PageEdit::Rotate(vec![0], Rotation::Clockwise90),
            &mut none(),
        )
        .unwrap_err();
        match error {
            ReplaceError::Refused(ReplaceRefusal::CatalogData(keys)) => {
                assert_eq!(keys, vec!["Outlines"], "{label}");
            }
            other => panic!("{label}: expected Outlines refusal, got {other:?}"),
        }
        assert_eq!(fs::read(&path).unwrap(), bytes, "{label}");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "{label}");
    }
}

#[test]
fn catalog_data_and_document_properties_refuse_replace() {
    let set_catalog = |key: &str, value: Object| {
        let mut document = Document::load_mem(&plain(2)).unwrap();
        let root = document
            .trailer
            .get(b"Root")
            .unwrap()
            .as_reference()
            .unwrap();
        document
            .get_object_mut(root)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set(key, value);
        let mut out = Vec::new();
        document.save_to(&mut out).unwrap();
        out
    };
    let mut titled = Document::load_mem(&plain(2)).unwrap();
    let mut info = lopdf::Dictionary::new();
    info.set("Title", Object::string_literal("Report"));
    info.set("Producer", Object::string_literal("fixture"));
    let info = titled.add_object(info);
    titled.trailer.set("Info", info);
    let mut titled_bytes = Vec::new();
    titled.save_to(&mut titled_bytes).unwrap();

    let empty = || Object::Dictionary(lopdf::Dictionary::new());
    let cases: Vec<(&str, Vec<u8>, ReplaceRefusal)> = vec![
        (
            "unsupported-name-tree",
            set_catalog(
                "Names",
                Object::Dictionary(dictionary! { "JavaScript" => empty() }),
            ),
            ReplaceRefusal::CatalogData(vec!["Names".into()]),
        ),
        (
            "invalid-destination",
            set_catalog(
                "Dests",
                Object::Dictionary(dictionary! { "bad" => Object::Null }),
            ),
            ReplaceRefusal::CatalogData(vec!["Dests".into()]),
        ),
        (
            "print-page-range",
            set_catalog(
                "ViewerPreferences",
                Object::Dictionary(
                    dictionary! { "PrintPageRange" => vec![Object::Integer(1), Object::Integer(2)] },
                ),
            ),
            ReplaceRefusal::CatalogData(vec!["ViewerPreferences/PrintPageRange".into()]),
        ),
        (
            "escaped-name",
            set_catalog("Open#41ction", empty()),
            ReplaceRefusal::CatalogData(vec!["OpenAction".into()]),
        ),
        (
            "title",
            titled_bytes,
            ReplaceRefusal::DocumentInfo(vec!["Title".into()]),
        ),
    ];
    for (label, bytes, want) in cases {
        let dir = tempfile::tempdir().unwrap();
        let path = write_source(dir.path(), "data.pdf", &bytes);
        let source = BoundSource::read(&path).unwrap();
        let error =
            prepare_replace(&source, &PageEdit::Reorder(vec![1, 0]), &mut none()).unwrap_err();
        match error {
            ReplaceError::Refused(got) => assert_eq!(got, want, "{label}"),
            other => panic!("{label}: {other:?}"),
        }
        assert_eq!(fs::read(&path).unwrap(), bytes, "{label}");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "{label}");
    }
    // Structure from the S1 fixture (outlines, form, tags, …) refuses too.
    let dir = tempfile::tempdir().unwrap();
    let path = write_source(dir.path(), "structure.pdf", &fixture::structure());
    let source = BoundSource::read(&path).unwrap();
    assert!(matches!(
        prepare_replace(&source, &PageEdit::Delete(vec![0]), &mut none()),
        Err(ReplaceError::Refused(_))
    ));
    assert_eq!(fs::read(&path).unwrap(), fixture::structure());
}

// ---- Binding to path, identity and revision ----

fn assert_conflict(result: Result<PublishedOutput, ReplaceError>, label: &str) {
    let error = result.unwrap_err();
    assert!(
        matches!(&error, ReplaceError::Output(OutputError::RevisionConflict)),
        "{label}: {error:?}"
    );
}

#[test]
fn a_newer_revision_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_source(dir.path(), "doc.pdf", &plain(3));
    let source = BoundSource::read(&path).unwrap();
    let plan = prepare_replace(&source, &PageEdit::Delete(vec![0]), &mut none()).unwrap();
    // Rewritten in place: same file, new bytes.
    let newer = plain(4);
    fs::write(&path, &newer).unwrap();
    assert_conflict(plan.replace(&mut none()), "newer revision");
    assert_eq!(fs::read(&path).unwrap(), newer);
    assert!(service_entries(dir.path()).is_empty());
}

#[test]
fn a_different_file_renamed_onto_the_path_is_refused_even_with_identical_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = plain(3);
    let path = write_source(dir.path(), "doc.pdf", &bytes);
    // A byte-identical second file, as a second merge input might be.
    let twin = write_source(dir.path(), "twin.pdf", &bytes);
    let source = BoundSource::read(&path).unwrap();
    let twin_source = BoundSource::read(&twin).unwrap();
    assert_eq!(source.bytes(), twin_source.bytes());
    assert_ne!(source.identity(), twin_source.identity());

    let plan = prepare_replace(&source, &PageEdit::Delete(vec![0]), &mut none()).unwrap();
    fs::rename(&twin, &path).unwrap();
    #[cfg(unix)]
    let renamed_ino = {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(&path).unwrap().ino()
    };
    assert_conflict(plan.replace(&mut none()), "renamed onto path");
    assert_eq!(fs::read(&path).unwrap(), bytes);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(fs::metadata(&path).unwrap().ino(), renamed_ino);
    }
    assert!(service_entries(dir.path()).is_empty());
}

#[test]
fn a_plan_writes_only_its_own_file() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = plain(3);
    let path = write_source(dir.path(), "doc.pdf", &bytes);
    let other = write_source(dir.path(), "other.pdf", &bytes);
    let source = BoundSource::read(&path).unwrap();
    let plan = prepare_replace(&source, &PageEdit::Delete(vec![0]), &mut none()).unwrap();
    let published = plan.replace(&mut none()).unwrap();
    assert_eq!(published.path, path);
    assert_eq!(texts(&fs::read(&path).unwrap()), ["Page 2", "Page 3"]);
    assert_eq!(
        fs::read(&other).unwrap(),
        bytes,
        "the unrelated file is untouched"
    );
}

#[test]
fn a_swapped_folder_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("vault");
    fs::create_dir(&folder).unwrap();
    let bytes = plain(2);
    let path = write_source(&folder, "doc.pdf", &bytes);
    let source = BoundSource::read(&path).unwrap();
    let plan = prepare_replace(&source, &PageEdit::Reorder(vec![1, 0]), &mut none()).unwrap();
    fs::rename(&folder, dir.path().join("vault-old")).unwrap();
    fs::create_dir(&folder).unwrap();
    fs::copy(dir.path().join("vault-old/doc.pdf"), &path).unwrap();
    assert_conflict(plan.replace(&mut none()), "swapped folder");
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(
        fs::read(dir.path().join("vault-old/doc.pdf")).unwrap(),
        bytes
    );
    assert!(service_entries(&folder).is_empty());
}

/// The handle prepare reads through is checked too: a different file
/// renamed onto the path after the binding pre-check, but before staging,
/// is refused (Unix: prepare's own handle; Windows: `preimage_identity`).
#[test]
fn identity_is_checked_against_the_prepared_handle() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = plain(2);
    let path = write_source(dir.path(), "doc.pdf", &bytes);
    let twin = write_source(dir.path(), "twin.pdf", &bytes);
    let source = BoundSource::read(&path).unwrap();
    let plan = prepare_replace(&source, &PageEdit::Reorder(vec![1, 0]), &mut none()).unwrap();
    let (rename_from, rename_to) = (twin.clone(), path.clone());
    let error = crate::output::replace_bound_with_hooks(
        &source,
        &plan.output.bytes,
        crate::OutputCheck::new(),
        TestHooks {
            before_prepare: Some(Box::new(move || {
                fs::rename(&rename_from, &rename_to).unwrap()
            })),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(error, OutputError::RevisionConflict), "{error:?}");
    assert!(!twin.exists(), "the hook ran");
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert!(service_entries(dir.path()).is_empty());
}

// ---- Cancel ----

#[test]
fn cancel_before_or_during_replace_leaves_the_original() {
    use std::sync::atomic::AtomicBool;
    let dir = tempfile::tempdir().unwrap();
    let bytes = form_pdf(Form::Normal);
    let path = write_source(dir.path(), "doc.pdf", &bytes);
    let source = BoundSource::read(&path).unwrap();

    // Raised before prepare: nothing runs.
    let flag = AtomicBool::new(true);
    let error = prepare_replace(
        &source,
        &PageEdit::Delete(vec![0]),
        &mut OpControl::new().with_cancel(&flag),
    )
    .unwrap_err();
    assert!(matches!(
        error,
        ReplaceError::PageOp(PageOpError::Cancelled)
    ));

    // Raised after staging, while the staged file is verified.
    let flag = AtomicBool::new(false);
    let plan = prepare_replace(&source, &PageEdit::Delete(vec![0]), &mut none()).unwrap();
    let error = plan
        .replace_with(
            &mut OpControl::new().with_cancel(&flag),
            |source, bytes, check| {
                crate::output::replace_bound_with_hooks(
                    source,
                    bytes,
                    check,
                    TestHooks {
                        after_stage: Some(Box::new(|_| flag.store(true, Ordering::Relaxed))),
                        ..Default::default()
                    },
                )
            },
        )
        .unwrap_err();
    assert!(
        matches!(error, ReplaceError::PageOp(PageOpError::Cancelled)),
        "{error:?}"
    );
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert!(service_entries(dir.path()).is_empty());

    // Raised between prepare and replace.
    let plan = prepare_replace(&source, &PageEdit::Delete(vec![0]), &mut none()).unwrap();
    let error = plan
        .replace(&mut OpControl::new().with_cancel(&flag))
        .unwrap_err();
    assert!(matches!(
        error,
        ReplaceError::PageOp(PageOpError::Cancelled)
    ));
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn cancel_after_verification_preserves_the_original() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = plain(2);
    let path = write_source(dir.path(), "doc.pdf", &bytes);
    let source = BoundSource::read(&path).unwrap();
    let plan = prepare_replace(&source, &PageEdit::Delete(vec![0]), &mut none()).unwrap();
    let flag = AtomicBool::new(false);

    let result = plan.replace_with(
        &mut OpControl::new().with_cancel(&flag),
        |source, bytes, check| {
            crate::output::replace_bound_with_hooks(
                source,
                bytes,
                check,
                TestHooks {
                    before_publish: Some(Box::new(|| flag.store(true, Ordering::Release))),
                    ..Default::default()
                },
            )
        },
    );

    assert!(flag.load(Ordering::Acquire), "the publication hook ran");
    assert!(
        fs::read(&path).unwrap() == bytes,
        "the original changed: {result:?}"
    );
    assert!(
        matches!(result, Err(ReplaceError::PageOp(PageOpError::Cancelled))),
        "{result:?}"
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

/// A failed verification after staging leaves no staging file, backup or
/// replacement, on every platform's atomic writer.
#[test]
fn a_failed_check_leaves_no_replacement_or_backup() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = plain(2);
    let path = write_source(dir.path(), "doc.pdf", &bytes);
    let source = BoundSource::read(&path).unwrap();
    let mut plan = prepare_replace(&source, &PageEdit::Reorder(vec![1, 0]), &mut none()).unwrap();
    // Valid PDF, wrong page order.
    plan.output.bytes = plain(2);
    let error = plan.replace(&mut none()).unwrap_err();
    assert!(
        matches!(
            &error,
            ReplaceError::Output(OutputError::VerificationFailed(_))
        ),
        "{error:?}"
    );
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}
