//! Fixture matrix and independent-reader helper (#3371).

use crate::fixture::{self, FieldKind};
use crate::*;
use ::core::prelude::v1::test;
use lopdf::{Document, Object};
use pdfium_render::prelude::{PdfFormFieldCommon, PdfFormFieldType, PdfPageAnnotationType};
use std::collections::BTreeMap;

fn widgets_by_field(bytes: Vec<u8>) -> BTreeMap<String, (PdfFormFieldType, usize)> {
    with_engine(move |engine| {
        let document = engine.pdfium().load_pdf_from_byte_vec(bytes, None).unwrap();
        assert!(document.form().is_some(), "PDFium sees the AcroForm");
        let mut fields = BTreeMap::new();
        for page in document.pages().iter() {
            for annotation in page.annotations().iter() {
                let Some(field) = annotation.as_form_field() else {
                    continue;
                };
                let entry = fields
                    .entry(field.name().unwrap_or_default())
                    .or_insert((field.field_type(), 0));
                assert_eq!(entry.0, field.field_type());
                entry.1 += 1;
            }
        }
        fields
    })
    .unwrap()
}

fn pdfium_kind(kind: FieldKind) -> PdfFormFieldType {
    match kind {
        FieldKind::Text => PdfFormFieldType::Text,
        FieldKind::Checkbox => PdfFormFieldType::Checkbox,
        FieldKind::Radio => PdfFormFieldType::RadioButton,
        FieldKind::Combo => PdfFormFieldType::ComboBox,
        FieldKind::List => PdfFormFieldType::ListBox,
    }
}

fn acroform(document: &Document) -> &lopdf::Dictionary {
    let catalog = document.catalog().unwrap();
    let (_, form) = document
        .dereference(catalog.get(b"AcroForm").unwrap())
        .unwrap();
    form.as_dict().unwrap()
}

#[test]
fn form_fixture_has_every_field_kind_in_both_appearance_modes() {
    let expected: BTreeMap<String, (PdfFormFieldType, usize)> = fixture::FORM_FIELDS
        .iter()
        .map(|&(name, kind, widgets)| (name.to_string(), (pdfium_kind(kind), widgets)))
        .collect();
    for need_appearances in [false, true] {
        let bytes = fixture::forms(need_appearances);
        let readback = fixture::assert_readable_everywhere(&bytes);
        assert_eq!(readback.pages, 1);
        assert_eq!(
            widgets_by_field(bytes.clone()),
            expected,
            "{need_appearances}"
        );

        let document = Document::load_mem(&bytes).unwrap();
        assert_eq!(
            acroform(&document)
                .get(b"NeedAppearances")
                .unwrap()
                .as_bool()
                .unwrap(),
            need_appearances
        );
        let widgets_with_ap = document
            .objects
            .values()
            .filter_map(|object| object.as_dict().ok())
            .filter(|dict| {
                dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(&b"Widget"[..])
            })
            .filter(|dict| dict.has(b"AP"))
            .count();
        let widgets: usize = fixture::FORM_FIELDS.iter().map(|field| field.2).sum();
        assert_eq!(
            widgets_with_ap,
            if need_appearances { 0 } else { widgets },
            "{need_appearances}"
        );
    }
    // Non-Latin values survive as UTF-16 text strings.
    let values = with_engine(|engine| {
        let document = engine
            .pdfium()
            .load_pdf_from_byte_vec(fixture::forms(false), None)
            .unwrap();
        document
            .form()
            .unwrap()
            .field_values(document.pages())
            .into_iter()
            .collect::<BTreeMap<_, _>>()
    })
    .unwrap();
    assert_eq!(values["ru"].as_deref(), Some("Привет, мир"));
    assert_eq!(values["he"].as_deref(), Some("שלום עולם"));
    assert_eq!(values["address.city"].as_deref(), Some("Haifa"));
}

#[test]
fn image_fixture_covers_the_encodings_and_renders_in_both_engines() {
    let bytes = fixture::images();
    let readback = fixture::assert_readable_everywhere(&bytes);
    assert_eq!(readback.pages, 1);

    let document = Document::load_mem(&bytes).unwrap();
    let mut images = Vec::new();
    for object in document.objects.values() {
        let Ok(stream) = object.as_stream() else {
            continue;
        };
        let dict = &stream.dict;
        if dict.get(b"Subtype").and_then(Object::as_name).ok() != Some(b"Image") {
            continue;
        }
        let name = |key: &[u8]| {
            dict.get(key)
                .and_then(Object::as_name)
                .map(|name| String::from_utf8_lossy(name).into_owned())
                .unwrap_or_default()
        };
        images.push((
            name(b"Filter"),
            name(b"ColorSpace"),
            dict.get(b"BitsPerComponent").unwrap().as_i64().unwrap(),
            dict.has(b"SMask"),
        ));
    }
    images.sort();
    let expected = |f: &str, cs: &str, bpc, smask| (f.to_string(), cs.to_string(), bpc, smask);
    assert_eq!(
        images,
        vec![
            expected("", "DeviceGray", 1, false),
            expected("DCTDecode", "DeviceCMYK", 8, false),
            expected("DCTDecode", "DeviceRGB", 8, false),
            expected("FlateDecode", "DeviceGray", 8, false), // the SMask
            expected("FlateDecode", "DeviceRGB", 8, false),  // ImFlate
            expected("FlateDecode", "DeviceRGB", 8, false),  // ImInner (Form XObject)
            expected("FlateDecode", "DeviceRGB", 8, true),
        ]
    );
    let content =
        String::from_utf8_lossy(&document.get_page_content(document.get_pages()[&1])).into_owned();
    assert_eq!(
        content.matches("/ImDct Do").count(),
        2,
        "one image used twice"
    );
    assert!(content.contains("BI ") && content.contains("/Fx Do"));

    // Every placement draws something in both renderers, at its own rectangle.
    let pdfium = PdfDocument::open(bytes.clone(), None).unwrap();
    let pdfium = pdfium.render(0, 612).unwrap();
    let hayro = fixture::hayro_render(&bytes, 0, 612).unwrap();
    assert_eq!((hayro.width, hayro.height), (612, 792));
    let pdfium_rgb = |(x, y): (u32, u32)| {
        let at = ((y * 612 + x) * 4) as usize;
        [pdfium.bgra[at + 2], pdfium.bgra[at + 1], pdfium.bgra[at]]
    };
    for (name, [x0, y0, x1, y1]) in fixture::IMAGE_FIXTURE {
        let (x, y) = (((x0 + x1) / 2.) as u32, (792. - (y0 + y1) / 2.) as u32);
        let h = hayro.pixel(x, y);
        eprintln!(
            "FIXTURE image {name} centre: PDFium {:?} hayro {:?}",
            pdfium_rgb((x, y)),
            &h[..3]
        );
        let rect = [
            *x0 as u32,
            (792. - y1) as u32,
            *x1 as u32,
            (792. - y0) as u32,
        ];
        assert!(hayro.ink_in(rect) > 1000, "hayro draws {name}");
    }
    // Colour controls: the solid images land with their own colour in both engines.
    let centre = |index: usize| {
        let [x0, y0, x1, y1] = fixture::IMAGE_FIXTURE[index].1;
        (((x0 + x1) / 2.) as u32, (792. - (y0 + y1) / 2.) as u32)
    };
    for (index, check) in [
        (
            2usize,
            (|[r, g, b]: [u8; 3]| b > 200 && r < 60 && g < 60) as fn([u8; 3]) -> bool,
        ), // blue
        (6, |[r, g, b]| r > 200 && (90..170).contains(&g) && b < 60), // orange, inside the Form XObject
        (5, |[r, g, b]| r > 200 && g < 60 && b > 200),                // magenta inline image
        (1, |[r, g, b]| r < 100 && g > 120 && b > 120),               // cyan from CMYK
    ] {
        let at = centre(index);
        let h = hayro.pixel(at.0, at.1);
        assert!(
            check(pdfium_rgb(at)),
            "PDFium {index}: {:?}",
            pdfium_rgb(at)
        );
        assert!(check([h[0], h[1], h[2]]), "hayro {index}: {h:?}");
    }
}

#[test]
fn structure_fixture_has_outlines_forms_annotations_sizes_and_rotation() {
    let bytes = fixture::structure();
    let readback = fixture::assert_readable_everywhere(&bytes);
    assert_eq!(readback.pages, fixture::STRUCTURE_PAGES.len());

    let document = Document::load_mem(&bytes).unwrap();
    let pages = document.get_pages();
    for (index, &(width, height, rotate)) in fixture::STRUCTURE_PAGES.iter().enumerate() {
        let page = document.get_dictionary(pages[&(index as u32 + 1)]).unwrap();
        assert_eq!(
            page.get(b"Rotate").unwrap().as_i64().unwrap(),
            i64::from(rotate)
        );
        let media: Vec<f32> = page
            .get(b"MediaBox")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_float().unwrap())
            .collect();
        assert_eq!(media, vec![0., 0., width, height]);
    }
    let first = document.get_dictionary(pages[&1]).unwrap();
    assert_eq!(first.get(b"Annots").unwrap().as_array().unwrap().len(), 4);
    assert_eq!(
        acroform(&document)
            .get(b"Fields")
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // PDFium: rotation swaps the displayed size, outlines and the form are visible.
    let pdf = PdfDocument::open(bytes.clone(), None).unwrap();
    let sizes: Vec<(f32, f32)> = pdf.sizes().iter().map(|s| (s.width, s.height)).collect();
    assert_eq!(
        sizes,
        vec![(612., 792.), (595., 842.), (200., 300.), (792., 612.)]
    );
    let (titles, form, links) = with_engine(move |engine| {
        let document = engine.pdfium().load_pdf_from_byte_vec(bytes, None).unwrap();
        let titles: Vec<String> = document
            .bookmarks()
            .iter()
            .filter_map(|bookmark| bookmark.title())
            .collect();
        let page = document.pages().get(0).unwrap();
        let link_annotations = page
            .annotations()
            .iter()
            .filter(|annotation| annotation.annotation_type() == PdfPageAnnotationType::Link)
            .count();
        // pdfium-render 0.9.6 `PdfPageLinks::get(i)` passes `i` as the
        // FPDFLink_Enumerate annotation cursor, so a non-link annotation
        // before a link (the widget here) yields that link twice.
        let enumerated = page.links().iter().count();
        (
            titles,
            document.form().is_some(),
            (link_annotations, enumerated),
        )
    })
    .unwrap();
    assert_eq!(
        titles,
        vec!["Introduction".to_string(), "Глава 2".to_string()]
    );
    assert!(form);
    assert_eq!(
        links,
        (2, 3),
        "two link annotations; pdfium-render enumerates three"
    );
}

#[test]
fn signed_fixture_has_one_signature_with_a_whole_file_byte_range() {
    let bytes = fixture::signed();
    fixture::assert_readable_everywhere(&bytes);
    let document = Document::load_mem(&bytes).unwrap();
    let signature = document
        .objects
        .values()
        .filter_map(|object| object.as_dict().ok())
        .find(|dict| dict.get(b"Type").and_then(Object::as_name).ok() == Some(&b"Sig"[..]))
        .unwrap();
    let range: Vec<i64> = signature
        .get(b"ByteRange")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_i64().unwrap())
        .collect();
    assert_eq!(range[0], 0);
    assert_eq!(range[2] + range[3], bytes.len() as i64);
    assert_eq!(bytes[range[1] as usize], b'<');
    assert_eq!(bytes[range[2] as usize - 1], b'>');
    let signatures = with_engine(move |engine| {
        let document = engine.pdfium().load_pdf_from_byte_vec(bytes, None).unwrap();
        document.signatures().len()
    })
    .unwrap();
    assert_eq!(signatures, 1);
    // Control: the unsigned structure fixture has none.
    let none = with_engine(|engine| {
        let document = engine
            .pdfium()
            .load_pdf_from_byte_vec(fixture::structure(), None)
            .unwrap();
        document.signatures().len()
    })
    .unwrap();
    assert_eq!(none, 0);
}

#[test]
fn truncated_and_reader_specific_files_fail_the_independent_reader_check() {
    let bytes = fixture::structure();
    // Positive control: the whole file passes.
    assert!(fixture::readable_everywhere(&bytes).is_ok());

    let truncated = &bytes[..bytes.len() * 2 / 3];
    let error = fixture::readable_everywhere(truncated).unwrap_err();
    eprintln!(
        "NEGATIVE truncated to {} of {} bytes: {error}",
        truncated.len(),
        bytes.len()
    );
    let panicked = std::panic::catch_unwind(|| fixture::assert_readable_everywhere(truncated));
    assert!(
        panicked.is_err(),
        "assert_readable_everywhere panics on a truncated file"
    );

    assert!(fixture::readable_everywhere(b"not a PDF").is_err());
    // A page with no marks at all is rejected as blank, not counted as read.
    let mut w = fixture::Writer::new();
    let content = w.stream("", b"1 1 1 rg 0 0 200 200 re f");
    let page = w.add(format!(
        "<< /Type /Page /Parent 3 0 R /MediaBox [0 0 200 200] /Contents {content} 0 R >>"
    ));
    let pages = w.add(format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"));
    let catalog = w.add(format!("<< /Type /Catalog /Pages {pages} 0 R >>"));
    let blank = w.finish(catalog);
    let error = fixture::readable_everywhere(&blank).unwrap_err();
    assert!(error.contains("blank"), "{error}");
}

#[test]
fn zlib_stored_streams_decode_in_lopdf() {
    for len in [1usize, 65_535, 65_536, 200_000] {
        let data: Vec<u8> = (0..len).map(|i| (i * 7) as u8).collect();
        let mut w = fixture::Writer::new();
        let stream = w.stream("/Filter /FlateDecode", &fixture::zlib_stored(&data));
        let catalog = w.add(format!("<< /Type /Catalog /Pages {} 0 R >>", stream + 2));
        w.add("<< /Type /Pages /Kids [] /Count 0 >>");
        let bytes = w.finish(catalog);
        let document = Document::load_mem(&bytes).unwrap();
        let decoded = document
            .get_object((stream as u32, 0))
            .unwrap()
            .as_stream()
            .unwrap()
            .decompressed_content()
            .unwrap();
        assert_eq!(decoded, data, "{len}");
    }
}
