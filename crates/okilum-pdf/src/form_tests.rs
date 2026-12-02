//! Acceptance and regression tests for AcroForm inspection, filling and
//! flattening (#3375, PDF tool slice S5).

use crate::fixture::{self, Writer};
use crate::*;
use ::core::prelude::v1::test;
use lopdf::{Document, Object};
use std::collections::BTreeMap;

/// Build a minimal PDF containing an XFA entry under `/AcroForm`.
/// When `hybrid` is true, also includes a regular AcroForm text field.
fn xfa_fixture(hybrid: bool) -> Vec<u8> {
    let mut w = Writer::new();
    let catalog = w.reserve();
    let pages = w.reserve();
    let page = w.reserve();
    let helv = w.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let content = w.stream("", b"BT /F1 18 Tf 72 750 Td (XFA fixture) Tj ET");
    let xfa_stream = w.stream(
        "",
        b"<xdp:xdp xmlns:xdp=\"http://ns.adobe.com/xdp/\"><template/></xdp:xdp>",
    );
    let mut annots = Vec::new();
    let mut fields = Vec::new();
    if hybrid {
        let field = w.add(format!(
            "<< /Type /Annot /Subtype /Widget /F 4 /P {page} 0 R /Rect [100 700 400 720] \
             /FT /Tx /T (name) /V (Ada) /DA (/Helv 10 Tf 0 g) >>"
        ));
        annots.push(format!("{field} 0 R"));
        fields.push(format!("{field} 0 R"));
    }
    w.set(
        page,
        format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 {helv} 0 R /Helv {helv} 0 R >> >> \
             /Contents {content} 0 R /Annots [{}] >>",
            annots.join(" ")
        ),
    );
    w.set(
        pages,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"),
    );
    let acroform = w.add(format!(
        "<< /Fields [{}] /XFA {xfa_stream} 0 R >>",
        fields.join(" ")
    ));
    w.set(
        catalog,
        format!("<< /Type /Catalog /Pages {pages} 0 R /AcroForm {acroform} 0 R >>"),
    );
    w.finish(catalog)
}

/// Read `/V` for a field (by fully qualified name, e.g. `"address.street"` or `"color"`)
/// directly from the PDF object graph via `lopdf`.
fn lopdf_field_value(bytes: &[u8], qualified_name: &str) -> Option<String> {
    let doc = Document::load_mem(bytes).unwrap();
    let catalog = doc.catalog().unwrap();
    let (_, acroform) = doc.dereference(catalog.get(b"AcroForm").ok()?).ok()?;
    let fields = acroform
        .as_dict()
        .ok()?
        .get(b"Fields")
        .ok()?
        .as_array()
        .ok()?;

    fn search(doc: &Document, refs: &[Object], prefix: &str, target: &str) -> Option<String> {
        for obj in refs {
            let Ok((_, resolved)) = doc.dereference(obj) else {
                continue;
            };
            let Ok(dict) = resolved.as_dict() else {
                continue;
            };
            let partial = dict
                .get(b"T")
                .ok()
                .and_then(|t| lopdf::decode_text_string(t).ok())
                .unwrap_or_default();
            let full = if prefix.is_empty() {
                partial
            } else if partial.is_empty() {
                prefix.to_string()
            } else {
                format!("{prefix}.{partial}")
            };
            if full == target {
                let v = dict.get(b"V").ok()?;
                let (_, v) = doc.dereference(v).ok()?;
                return match v {
                    Object::String(..) => lopdf::decode_text_string(v).ok(),
                    Object::Name(n) => Some(String::from_utf8_lossy(n).into_owned()),
                    Object::Array(arr) => {
                        let parts: Vec<String> = arr
                            .iter()
                            .filter_map(|item| {
                                let (_, item) = doc.dereference(item).ok()?;
                                lopdf::decode_text_string(item).ok()
                            })
                            .collect();
                        Some(parts.join(","))
                    }
                    _ => None,
                };
            }
            if let Ok(kids) = dict.get(b"Kids").and_then(Object::as_array) {
                if let Some(found) = search(doc, kids, &full, target) {
                    return Some(found);
                }
            }
        }
        None
    }

    search(&doc, fields, "", qualified_name)
}

/// Count `/Subtype /Widget` annotations referenced from pages via `lopdf`.
fn lopdf_page_widget_count(bytes: &[u8]) -> usize {
    let doc = Document::load_mem(bytes).unwrap();
    let mut count = 0;
    for (_, page_id) in doc.get_pages() {
        let Ok(page) = doc.get_dictionary(page_id) else {
            continue;
        };
        let Ok(annots_obj) = page.get(b"Annots") else {
            continue;
        };
        let Ok((_, annots_resolved)) = doc.dereference(annots_obj) else {
            continue;
        };
        let Ok(annots) = annots_resolved.as_array() else {
            continue;
        };
        for annot in annots {
            let Ok((_, resolved)) = doc.dereference(annot) else {
                continue;
            };
            if let Ok(dict) = resolved.as_dict() {
                if dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(&b"Widget"[..]) {
                    count += 1;
                }
            }
        }
    }
    count
}

/// Count differing pixels inside `[x0, y0, x1, y1)` between two same-size hayro renders.
fn hayro_diff_in(
    a: &fixture::RgbaBitmap,
    b: &fixture::RgbaBitmap,
    [x0, y0, x1, y1]: [u32; 4],
) -> usize {
    assert_eq!((a.width, a.height), (b.width, b.height));
    (y0..y1.min(a.height))
        .flat_map(|y| (x0..x1.min(a.width)).map(move |x| (x, y)))
        .filter(|&(x, y)| a.pixel(x, y) != b.pixel(x, y))
        .count()
}

#[test]
fn list_fields_reports_all_fixture_kinds_in_both_appearance_modes() {
    for need_appearances in [false, true] {
        let bytes = fixture::forms(need_appearances);
        let fields = list_form_fields(&bytes, None)
            .unwrap_or_else(|e| panic!("list_form_fields({need_appearances}): {e}"));
        let by_name: BTreeMap<&str, &FormField> =
            fields.iter().map(|f| (f.name.as_str(), f)).collect();

        assert_eq!(
            fields.len(),
            fixture::FORM_FIELDS.len(),
            "need_appearances={need_appearances}"
        );

        let name = by_name["name"];
        assert_eq!(name.kind, FormFieldKind::Text);
        assert_eq!(name.value, FormValue::Text("Ada".into()));
        assert!(!name.read_only);
        assert!(!name.multiline);
        assert_eq!(name.pages, vec![0]);

        let notes = by_name["notes"];
        assert_eq!(notes.kind, FormFieldKind::Text);
        assert_eq!(notes.value, FormValue::Text("Line one\rLine two".into()));
        assert!(notes.multiline);

        let id = by_name["id"];
        assert_eq!(id.kind, FormFieldKind::Text);
        assert_eq!(id.value, FormValue::Text("ID-0042".into()));
        assert!(id.read_only);

        assert_eq!(by_name["ru"].value, FormValue::Text("Привет, мир".into()));
        assert_eq!(by_name["he"].value, FormValue::Text("שלום עולם".into()));
        assert_eq!(
            by_name["address.street"].value,
            FormValue::Text("Main St 1".into())
        );
        assert_eq!(
            by_name["address.city"].value,
            FormValue::Text("Haifa".into())
        );

        let agree = by_name["agree"];
        assert_eq!(agree.kind, FormFieldKind::Checkbox);
        assert_eq!(agree.value, FormValue::Checkbox(true));
        assert!(!agree.read_only);

        let color = by_name["color"];
        assert_eq!(color.kind, FormFieldKind::Radio);
        assert_eq!(color.value, FormValue::Radio(Some("red".into())));
        if !need_appearances {
            assert_eq!(color.options, vec!["red".to_string(), "blue".to_string()]);
        }

        let country = by_name["country"];
        assert_eq!(country.kind, FormFieldKind::Combo);
        assert_eq!(country.value, FormValue::Combo(Some("Israel".into())));
        assert_eq!(
            country.options,
            vec!["English", "Israel", "Germany", "Russia"]
        );

        let langs = by_name["langs"];
        assert_eq!(langs.kind, FormFieldKind::List);
        assert_eq!(langs.value, FormValue::List(vec!["English".into()]));
        assert_eq!(
            langs.options,
            vec!["English", "Israel", "Germany", "Russia"]
        );
    }
}

#[test]
fn fill_sets_every_field_kind_with_lopdf_and_hayro_readback() {
    for need_appearances in [false, true] {
        let mut values = BTreeMap::new();
        values.insert(
            "name".into(),
            FormValue::Text("WWWWWWWWWWWWWWWWWWWW".into()),
        );
        values.insert(
            "notes".into(),
            FormValue::Text("First filled\r\nSecond filled".into()),
        );
        values.insert("address.street".into(), FormValue::Text("Herzl 99".into()));
        values.insert("address.city".into(), FormValue::Text("Tel Aviv".into()));
        values.insert("ru".into(), FormValue::Text("Новый текст".into()));
        values.insert("he".into(), FormValue::Text("טקסט חדש".into()));
        values.insert("agree".into(), FormValue::Checkbox(false));
        if !need_appearances {
            // `fixture::forms(true)` omits `/AP` and `/Opt` on the radio widgets,
            // so the `"blue"` state name does not exist in that fixture.
            values.insert("color".into(), FormValue::Radio(Some("blue".into())));
        }
        values.insert("country".into(), FormValue::Combo(Some("Germany".into())));
        values.insert("langs".into(), FormValue::List(vec!["Russia".into()]));

        let original = fixture::forms(need_appearances);
        let filled = fill_form(
            &original,
            None,
            &values,
            FormFillOptions {
                flatten: false,
                ..Default::default()
            },
        )
        .unwrap_or_else(|e| panic!("fill_form({need_appearances}): {e}"));

        // Independent-reader check: PDFium + lopdf + hayro all accept it.
        let readback = fixture::assert_readable_everywhere(&filled);
        assert_eq!(readback.pages, 1);

        // Read back through our own PDFium lister.
        let listed: BTreeMap<String, FormValue> = list_form_fields(&filled, None)
            .unwrap()
            .into_iter()
            .map(|f| (f.name, f.value))
            .collect();
        for (k, v) in &values {
            assert_eq!(
                listed.get(k),
                Some(v),
                "PDFium readback mismatch for {k} (need_appearances={need_appearances})"
            );
        }

        // Independent lopdf /V readback.
        assert_eq!(
            lopdf_field_value(&filled, "name").as_deref(),
            Some("WWWWWWWWWWWWWWWWWWWW")
        );
        assert_eq!(
            lopdf_field_value(&filled, "notes").as_deref(),
            Some("First filled\r\nSecond filled")
        );
        assert_eq!(
            lopdf_field_value(&filled, "address.street").as_deref(),
            Some("Herzl 99")
        );
        assert_eq!(
            lopdf_field_value(&filled, "address.city").as_deref(),
            Some("Tel Aviv")
        );
        assert_eq!(
            lopdf_field_value(&filled, "ru").as_deref(),
            Some("Новый текст")
        );
        assert_eq!(
            lopdf_field_value(&filled, "he").as_deref(),
            Some("טקסט חדש")
        );
        assert_eq!(lopdf_field_value(&filled, "agree").as_deref(), Some("Off"));
        if !need_appearances {
            assert_eq!(lopdf_field_value(&filled, "color").as_deref(), Some("blue"));
        }
        assert_eq!(
            lopdf_field_value(&filled, "country").as_deref(),
            Some("Germany")
        );
        assert_eq!(
            lopdf_field_value(&filled, "langs").as_deref(),
            Some("Russia")
        );

        // Independent hayro render check: appearance streams must reflect the new values!
        // Page is 612x792 pt; at px_width = 612, 1 px = 1 pt, y_px = 792 - y_pdf.
        let before = fixture::hayro_render(&original, 0, 612).unwrap();
        let after = fixture::hayro_render(&filled, 0, 612).unwrap();

        // Text `name` [100 700 400 720] -> [100, 72, 400, 92]: "WWWW..." has much more ink than "Ada".
        let name_rect = [100, 72, 400, 92];
        assert!(
            after.ink_in(name_rect) > before.ink_in(name_rect) + 200,
            "need_appearances={need_appearances}: name ink should grow (before={}, after={})",
            before.ink_in(name_rect),
            after.ink_in(name_rect)
        );

        // Checkbox `agree` [100 570 116 586] -> [100, 206, 116, 222]: unchecked.
        let agree_rect = [100, 206, 116, 222];
        if !need_appearances {
            assert!(
                after.ink_in(agree_rect) < before.ink_in(agree_rect),
                "checkbox ink should drop when unchecked (before={}, after={})",
                before.ink_in(agree_rect),
                after.ink_in(agree_rect)
            );
        }

        // Radio `color`: red [100 530 116 546] -> [100, 246, 116, 262], blue [140 530 156 546] -> [140, 246, 156, 262].
        if !need_appearances {
            let red_rect = [100, 246, 116, 262];
            let blue_rect = [140, 246, 156, 262];
            assert!(
                after.ink_in(blue_rect) > after.ink_in(red_rect),
                "blue radio should have more ink than red (red={}, blue={})",
                after.ink_in(red_rect),
                after.ink_in(blue_rect)
            );
        }

        // Combo `country` [100 490 300 510] -> [100, 282, 300, 302]: visible and changed.
        let country_rect = [100, 282, 300, 302];
        assert!(after.ink_in(country_rect) > 50);
        assert!(
            hayro_diff_in(&before, &after, country_rect) > 30,
            "need_appearances={need_appearances}: combo appearance should change"
        );

        // List `langs` [100 400 300 470] -> [100, 322, 300, 392]: visible and changed.
        let langs_rect = [100, 322, 300, 392];
        assert!(after.ink_in(langs_rect) > 50);
        assert!(
            hayro_diff_in(&before, &after, langs_rect) > 30,
            "need_appearances={need_appearances}: list appearance should change"
        );
    }
}

#[test]
fn flatten_removes_widgets_and_keeps_visible_values() {
    for need_appearances in [false, true] {
        let mut values = BTreeMap::new();
        values.insert(
            "name".into(),
            FormValue::Text("WWWWWWWWWWWWWWWWWWWW".into()),
        );
        if !need_appearances {
            values.insert("color".into(), FormValue::Radio(Some("blue".into())));
        }
        values.insert("country".into(), FormValue::Combo(Some("Germany".into())));

        let original = fixture::forms(need_appearances);
        assert_eq!(lopdf_page_widget_count(&original), 12);

        let flattened = fill_form(
            &original,
            None,
            &values,
            FormFillOptions {
                flatten: true,
                ..Default::default()
            },
        )
        .unwrap_or_else(|e| panic!("fill+flatten({need_appearances}): {e}"));

        fixture::assert_readable_everywhere(&flattened);

        // No widgets or form fields remain.
        assert_eq!(
            lopdf_page_widget_count(&flattened),
            0,
            "need_appearances={need_appearances}: widgets must be removed"
        );
        assert!(
            list_form_fields(&flattened, None).unwrap().is_empty(),
            "need_appearances={need_appearances}: list_form_fields must be empty after flatten"
        );

        // Visible values survive in hayro render!
        let before = fixture::hayro_render(&original, 0, 612).unwrap();
        let after = fixture::hayro_render(&flattened, 0, 612).unwrap();
        let name_rect = [100, 72, 400, 92];
        assert!(
            after.ink_in(name_rect) > before.ink_in(name_rect) + 200,
            "need_appearances={need_appearances}: flattened name value must remain visible (before={}, after={})",
            before.ink_in(name_rect),
            after.ink_in(name_rect)
        );
        if !need_appearances {
            let red_rect = [100, 246, 116, 262];
            let blue_rect = [140, 246, 156, 262];
            assert!(
                after.ink_in(blue_rect) > after.ink_in(red_rect),
                "flattened blue radio must remain visible"
            );
        }
        let country_rect = [100, 282, 300, 302];
        assert!(after.ink_in(country_rect) > 50);
    }
}

#[test]
fn xfa_files_report_unsupported_xfa_and_write_nothing() {
    for hybrid in [false, true] {
        let bytes = xfa_fixture(hybrid);
        assert_eq!(
            list_form_fields(&bytes, None),
            Err(FormError::Unsupported(UnsupportedFormFeature::Xfa)),
            "hybrid={hybrid}"
        );
        let mut sample = BTreeMap::new();
        sample.insert("name".into(), FormValue::Text("Ada".into()));
        assert_eq!(
            fill_form(&bytes, None, &sample, FormFillOptions::default()),
            Err(FormError::Unsupported(UnsupportedFormFeature::Xfa)),
            "hybrid={hybrid}"
        );
        assert_eq!(
            flatten_form(&bytes, None),
            Err(FormError::Unsupported(UnsupportedFormFeature::Xfa)),
            "hybrid={hybrid}"
        );

        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("xfa.pdf");
        std::fs::write(&src, &bytes).unwrap();
        let err =
            fill_form_to_file(&src, None, &sample, FormFillOptions::default(), None).unwrap_err();
        assert!(
            matches!(
                err,
                FormWriteError::Form(FormError::Unsupported(UnsupportedFormFeature::Xfa))
            ),
            "hybrid={hybrid}: got {err:?}"
        );
        let entries: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(entries.len(), 1, "XFA failure must write nothing");
    }
}

#[test]
fn invalid_inputs_and_read_only_fields_fail_without_writing() {
    let bytes = fixture::forms(false);
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("form.pdf");
    std::fs::write(&src, &bytes).unwrap();

    // Read-only field.
    let mut ro = BTreeMap::new();
    ro.insert("id".into(), FormValue::Text("hack".into()));
    assert!(matches!(
        fill_form_to_file(&src, None, &ro, FormFillOptions::default(), None),
        Err(FormWriteError::Form(FormError::FieldReadOnly(ref f))) if f == "id"
    ));

    // Missing field.
    let mut missing = BTreeMap::new();
    missing.insert("does_not_exist".into(), FormValue::Text("x".into()));
    assert!(matches!(
        fill_form_to_file(&src, None, &missing, FormFillOptions::default(), None),
        Err(FormWriteError::Form(FormError::FieldNotFound(ref f))) if f == "does_not_exist"
    ));

    // Wrong value kind.
    let mut wrong_kind = BTreeMap::new();
    wrong_kind.insert("name".into(), FormValue::Checkbox(true));
    assert!(matches!(
        fill_form_to_file(&src, None, &wrong_kind, FormFillOptions::default(), None),
        Err(FormWriteError::Form(FormError::InvalidValue { ref field, .. })) if field == "name"
    ));

    // Invalid option for radio / combo / list.
    let mut bad_radio = BTreeMap::new();
    bad_radio.insert("color".into(), FormValue::Radio(Some("green".into())));
    assert!(matches!(
        fill_form(&bytes, None, &bad_radio, FormFillOptions::default()),
        Err(FormError::InvalidValue { ref field, .. }) if field == "color"
    ));

    let mut bad_combo = BTreeMap::new();
    bad_combo.insert("country".into(), FormValue::Combo(Some("Mars".into())));
    assert!(matches!(
        fill_form(&bytes, None, &bad_combo, FormFillOptions::default()),
        Err(FormError::InvalidValue { ref field, .. }) if field == "country"
    ));

    // Unreadable file writes nothing.
    let bad_src = dir.path().join("broken.pdf");
    std::fs::write(&bad_src, b"not a pdf").unwrap();
    let mut sample = BTreeMap::new();
    sample.insert("name".into(), FormValue::Text("Ada".into()));
    assert!(matches!(
        fill_form_to_file(&bad_src, None, &sample, FormFillOptions::default(), None),
        Err(FormWriteError::Form(FormError::Unreadable))
    ));

    // Only the two source files exist in `dir`; nothing was written.
    let entries: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
    assert_eq!(entries.len(), 2);
}

#[test]
fn fill_and_flatten_to_file_use_safe_create_only_output_writer() {
    let original = fixture::forms(false);
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("application.pdf");
    std::fs::write(&src, &original).unwrap();

    let mut values = BTreeMap::new();
    values.insert("name".into(), FormValue::Text("Grace Hopper".into()));
    values.insert("country".into(), FormValue::Combo(Some("Germany".into())));

    let first = fill_form_to_file(&src, None, &values, FormFillOptions::default(), None).unwrap();
    assert_eq!(first.path, dir.path().join("application (filled).pdf"));
    assert!(first.displaced_backup.is_none());
    assert_eq!(first.pages, 1);

    // Original is untouched byte-for-byte.
    assert_eq!(std::fs::read(&src).unwrap(), original);

    // Second run does not overwrite; it advances to collision suffix ` 2`.
    let second = fill_form_to_file(&src, None, &values, FormFillOptions::default(), None).unwrap();
    assert_eq!(second.path, dir.path().join("application (filled) 2.pdf"));

    // Flatten-to-file writes `application (flattened).pdf` with 0 widgets.
    let flat = flatten_form_to_file(&first.path, None, None).unwrap();
    assert_eq!(
        flat.path,
        dir.path().join("application (filled) (flattened).pdf")
    );
    let flat_bytes = std::fs::read(&flat.path).unwrap();
    fixture::assert_readable_everywhere(&flat_bytes);
    assert_eq!(lopdf_page_widget_count(&flat_bytes), 0);
}

#[test]
fn round_trip_toggle_and_formless_pdf_behave_cleanly() {
    // Form-less PDF returns empty field list without error.
    let plain = fixture::pdf(&[(612., 792., [1., 1., 1.])]);
    assert!(list_form_fields(&plain, None).unwrap().is_empty());

    // Checkbox true -> false -> true and radio red -> blue -> red round-trip.
    let original = fixture::forms(false);
    let mut step1 = BTreeMap::new();
    step1.insert("agree".into(), FormValue::Checkbox(false));
    step1.insert("color".into(), FormValue::Radio(Some("blue".into())));
    let after1 = fill_form(&original, None, &step1, FormFillOptions::default()).unwrap();

    let mut step2 = BTreeMap::new();
    step2.insert("agree".into(), FormValue::Checkbox(true));
    step2.insert("color".into(), FormValue::Radio(Some("red".into())));
    let after2 = fill_form(&after1, None, &step2, FormFillOptions::default()).unwrap();
    fixture::assert_readable_everywhere(&after2);

    let fields: BTreeMap<String, FormValue> = list_form_fields(&after2, None)
        .unwrap()
        .into_iter()
        .map(|f| (f.name, f.value))
        .collect();
    assert_eq!(fields["agree"], FormValue::Checkbox(true));
    assert_eq!(fields["color"], FormValue::Radio(Some("red".into())));
    assert_eq!(lopdf_field_value(&after2, "agree").as_deref(), Some("Yes"));
    assert_eq!(lopdf_field_value(&after2, "color").as_deref(), Some("red"));

    // Standalone flatten_form without modifying values removes widgets and keeps ink.
    let flat = flatten_form(&original, None).unwrap();
    fixture::assert_readable_everywhere(&flat);
    assert_eq!(lopdf_page_widget_count(&flat), 0);
    let rendered = fixture::hayro_render(&flat, 0, 612).unwrap();
    assert!(rendered.ink_in([100, 72, 400, 92]) > 50);
    assert!(rendered.ink_in([100, 246, 116, 262]) > rendered.ink_in([140, 246, 156, 262]));
}

/// Build a signed PDF that also has a fillable AcroForm text field `note`.
fn signed_form_fixture(doc_mdp: Option<u8>) -> Vec<u8> {
    const PLACEHOLDER: &str = "[0 0000000000 0000000000 0000000000]";
    const SIG_HEX_LEN: usize = 2 * 1024;
    let mut w = Writer::new();
    let catalog = w.reserve();
    let pages = w.reserve();
    let page = w.reserve();
    let helv = w.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let reference = doc_mdp.map_or_else(String::new, |permission| {
        format!(
            "/Reference [<< /Type /SigRef /TransformMethod /DocMDP \
             /TransformParams << /Type /TransformParams /P {permission} /V /1.2 >> >>]"
        )
    });
    let signature = w.add(format!(
        "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached \
         /M (D:20261201000000Z) /ByteRange {PLACEHOLDER} /Contents <{}> {reference} >>",
        "0".repeat(SIG_HEX_LEN)
    ));
    let sig_field = w.add(format!(
        "<< /Type /Annot /Subtype /Widget /F 132 /P {page} 0 R /Rect [0 0 0 0] \
         /FT /Sig /T (Signature1) /V {signature} 0 R >>"
    ));
    let text_field = w.add(format!(
        "<< /Type /Annot /Subtype /Widget /F 4 /P {page} 0 R /Rect [100 650 400 670] \
         /FT /Tx /T (note) /V (Initial) /DA (/Helv 10 Tf 0 g) >>"
    ));
    let content = w.stream("", b"BT /F1 18 Tf 72 750 Td (Signed form) Tj ET");
    w.set(
        page,
        format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 {helv} 0 R /Helv {helv} 0 R >> >> \
             /Contents {content} 0 R /Annots [{sig_field} 0 R {text_field} 0 R] >>"
        ),
    );
    w.set(
        pages,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"),
    );
    let acroform = w.add(format!(
        "<< /Fields [{sig_field} 0 R {text_field} 0 R] /DA (/Helv 10 Tf 0 g) \
         /DR << /Font << /Helv {helv} 0 R >> >> /SigFlags 3 >>"
    ));
    let perms = if doc_mdp.is_some() {
        format!("/Perms << /DocMDP {signature} 0 R >>")
    } else {
        String::new()
    };
    w.set(
        catalog,
        format!("<< /Type /Catalog /Pages {pages} 0 R /AcroForm {acroform} 0 R {perms} >>"),
    );
    let mut out = w.finish(catalog);
    let find = |haystack: &[u8], needle: &[u8]| {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
            .expect("placeholder present")
    };
    let contents_start = find(&out, b"/Contents <0") + b"/Contents ".len();
    let contents_end = contents_start + SIG_HEX_LEN + 2;
    let byte_range = format!(
        "[0 {contents_start:010} {contents_end:010} {:010}]",
        out.len() - contents_end
    );
    let at = find(&out, PLACEHOLDER.as_bytes());
    out[at..at + byte_range.len()].copy_from_slice(byte_range.as_bytes());
    out
}

/// Build a PDF with a catalog `/Perms << /DocMDP ... >>` signature dictionary
/// not listed under `/AcroForm /Fields` (so PDFium's `FPDF_GetSignatureCount`
/// returns 0, exercising the structural signature detector).
fn perms_only_signed_fixture() -> Vec<u8> {
    let mut w = Writer::new();
    let catalog = w.reserve();
    let pages = w.reserve();
    let page = w.reserve();
    let helv = w.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let content = w.stream("", b"BT /F1 18 Tf 72 750 Td (Perms signed) Tj ET");
    let sig = w.add(
        "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached \
         /ByteRange [0 10 20 30] /Contents <0000> >>",
    );
    w.set(
        page,
        format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 {helv} 0 R >> >> /Contents {content} 0 R >>"
        ),
    );
    w.set(
        pages,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"),
    );
    w.set(
        catalog,
        format!("<< /Type /Catalog /Pages {pages} 0 R /Perms << /DocMDP {sig} 0 R >> >>"),
    );
    w.finish(catalog)
}

/// Build a PDF with a `/MaxLen 5` text field `code` and a comb text field `pin` (`/MaxLen 4`).
fn maxlen_and_comb_fixture() -> Vec<u8> {
    const FF_COMB: u32 = 1 << 24;
    let mut w = Writer::new();
    let catalog = w.reserve();
    let pages = w.reserve();
    let page = w.reserve();
    let helv = w.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let code = w.add(format!(
        "<< /Type /Annot /Subtype /Widget /F 4 /P {page} 0 R /Rect [100 700 300 720] \
         /FT /Tx /T (code) /V (AB) /MaxLen 5 /DA (/Helv 10 Tf 0 g) >>"
    ));
    let pin = w.add(format!(
        "<< /Type /Annot /Subtype /Widget /F 4 /P {page} 0 R /Rect [100 650 300 670] \
         /FT /Tx /T (pin) /V (12) /Ff {FF_COMB} /MaxLen 4 /DA (/Helv 10 Tf 0 g) >>"
    ));
    let content = w.stream("", b"BT /F1 14 Tf 72 750 Td (MaxLen fixture) Tj ET");
    w.set(
        page,
        format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 {helv} 0 R /Helv {helv} 0 R >> >> \
             /Contents {content} 0 R /Annots [{code} 0 R {pin} 0 R] >>"
        ),
    );
    w.set(
        pages,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"),
    );
    let acroform = w.add(format!(
        "<< /Fields [{code} 0 R {pin} 0 R] /DA (/Helv 10 Tf 0 g) \
         /DR << /Font << /Helv {helv} 0 R >> >> >>"
    ));
    w.set(
        catalog,
        format!("<< /Type /Catalog /Pages {pages} 0 R /AcroForm {acroform} 0 R >>"),
    );
    w.finish(catalog)
}

/// Build a PDF with a multi-select list box and `/Opt` `[export label]` choice fields.
fn multiselect_and_opt_pairs_fixture() -> Vec<u8> {
    const FF_COMBO: u32 = 1 << 17;
    const FF_MULTISELECT: u32 = 1 << 21;
    let mut w = Writer::new();
    let catalog = w.reserve();
    let pages = w.reserve();
    let page = w.reserve();
    let helv = w.add("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let tags = w.add(format!(
        "<< /Type /Annot /Subtype /Widget /F 4 /P {page} 0 R /Rect [100 600 300 690] \
         /FT /Ch /T (tags) /Ff {FF_MULTISELECT} \
         /Opt [(English) (Israel) (Germany) (Russia)] /V (English) /DA (/Helv 10 Tf 0 g) >>"
    ));
    let iso_country = w.add(format!(
        "<< /Type /Annot /Subtype /Widget /F 4 /P {page} 0 R /Rect [100 540 300 560] \
         /FT /Ch /T (iso_country) /Ff {FF_COMBO} \
         /Opt [[(en) (English)] [(de) (Germany)] [(il) (Israel)]] \
         /V (en) /I [0] /DA (/Helv 10 Tf 0 g) >>"
    ));
    let iso_langs = w.add(format!(
        "<< /Type /Annot /Subtype /Widget /F 4 /P {page} 0 R /Rect [100 420 300 510] \
         /FT /Ch /T (iso_langs) /Ff {FF_MULTISELECT} \
         /Opt [[(en) (English)] [(de) (Germany)] [(il) (Israel)]] \
         /V (en) /I [0] /DA (/Helv 10 Tf 0 g) >>"
    ));
    let content = w.stream("", b"BT /F1 14 Tf 72 750 Td (Choice fixture) Tj ET");
    w.set(
        page,
        format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 {helv} 0 R /Helv {helv} 0 R >> >> \
             /Contents {content} 0 R /Annots [{tags} 0 R {iso_country} 0 R {iso_langs} 0 R] >>"
        ),
    );
    w.set(
        pages,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"),
    );
    let acroform = w.add(format!(
        "<< /Fields [{tags} 0 R {iso_country} 0 R {iso_langs} 0 R] /DA (/Helv 10 Tf 0 g) \
         /DR << /Font << /Helv {helv} 0 R >> >> >>"
    ));
    w.set(
        catalog,
        format!("<< /Type /Catalog /Pages {pages} 0 R /AcroForm {acroform} 0 R >>"),
    );
    w.finish(catalog)
}

/// Build a minimal PDF whose trailer references an unsupported security handler
/// so PDFium returns `FPDF_ERR_SECURITY` (`OpenError::Unsupported`).
fn unsupported_security_fixture() -> Vec<u8> {
    let base = fixture::forms(false);
    let mut doc = Document::load_mem(&base).unwrap();
    let mut enc = lopdf::Dictionary::new();
    enc.set("Filter", Object::Name(b"CustomUnsupportedHandler".to_vec()));
    enc.set("V", Object::Integer(5));
    enc.set("R", Object::Integer(6));
    let enc_id = doc.add_object(Object::Dictionary(enc));
    doc.trailer.set("Encrypt", Object::Reference(enc_id));
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

/// Encrypt `fixture::forms(false)` with `lopdf` using RC4-128 (V2/R3).
fn encrypted_form_fixture(
    user_pw: &str,
    owner_pw: &str,
    permissions: lopdf::Permissions,
) -> Vec<u8> {
    let base = fixture::forms(false);
    let mut doc = Document::load_mem(&base).unwrap();
    if !doc.trailer.has(b"ID") {
        let id = Object::String(
            b"0123456789abcdef".to_vec(),
            lopdf::StringFormat::Hexadecimal,
        );
        doc.trailer.set("ID", Object::Array(vec![id.clone(), id]));
    }
    let version = lopdf::EncryptionVersion::V2 {
        document: &doc,
        owner_password: owner_pw,
        user_password: user_pw,
        key_length: 128,
        permissions,
    };
    let state = lopdf::EncryptionState::try_from(version).unwrap();
    doc.encrypt(&state).unwrap();
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

#[test]
fn dangling_form_field_allows_detection_extraction_and_flattening() {
    let mut doc = Document::load_mem(&fixture::forms(false)).unwrap();
    let form = doc
        .catalog()
        .unwrap()
        .get(b"AcroForm")
        .unwrap()
        .as_reference()
        .unwrap();
    doc.get_dictionary_mut(form)
        .unwrap()
        .get_mut(b"Fields")
        .unwrap()
        .as_array_mut()
        .unwrap()
        .push(Object::Reference((99999, 0)));
    let mut original = Vec::new();
    doc.save_to(&mut original).unwrap();

    let signed = has_signatures(&original, None);
    let extracted = extract(original.clone(), &[0], &mut OpControl::new());
    let flattened = flatten_form(&original, None);
    assert_eq!(signed, Ok(false));
    let extracted = extracted.unwrap();
    assert_eq!(extracted.page_count(), 1);
    assert!(!extracted.dropped.signatures);
    assert_eq!(lopdf_page_widget_count(&flattened.unwrap()), 0);
}

#[test]
fn indeterminate_signature_status_warns_on_extraction_and_blocks_flattening() {
    let mut doc = Document::load_mem(&fixture::forms(false)).unwrap();
    doc.catalog_mut().unwrap().set("Perms", Object::Integer(1));
    let mut original = Vec::new();
    doc.save_to(&mut original).unwrap();

    assert_eq!(has_signatures(&original, None), Err(OpenError::Unreadable));
    assert!(matches!(
        flatten_form(&original, None),
        Err(FormError::Unreadable)
    ));
    let extracted = extract(original, &[0], &mut OpControl::new()).unwrap();
    assert_eq!(extracted.page_count(), 1);
    assert!(extracted.dropped.signatures);
}

#[test]
fn empty_signature_field_does_not_block_flattening() {
    let mut doc = Document::load_mem(&signed_form_fixture(None)).unwrap();
    let field = doc
        .objects
        .values_mut()
        .filter_map(|obj| obj.as_dict_mut().ok())
        .find(|dict| {
            dict.get(b"FT")
                .and_then(Object::as_name)
                .is_ok_and(|name| name == b"Sig")
        })
        .unwrap();
    let signature_id = field.remove(b"V").unwrap().as_reference().unwrap();
    field.set("T", Object::string_literal("SignHere"));
    doc.objects.remove(&signature_id).unwrap();
    let mut original = Vec::new();
    doc.save_to(&mut original).unwrap();

    let flattened = flatten_form(&original, None).unwrap();
    assert_eq!(lopdf_page_widget_count(&flattened), 0);
    assert!(!has_signatures(&original, None).unwrap());
}

#[test]
fn read_only_certification_refuses_fill_before_publishing() {
    let original = signed_form_fixture(Some(1));
    let values = BTreeMap::from([("note".into(), FormValue::Text("Updated".into()))]);
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("certified-form.pdf");
    std::fs::write(&src, &original).unwrap();

    assert!(has_signatures(&original, None).unwrap());
    assert!(matches!(
        fill_form_to_file(&src, None, &values, FormFillOptions::default(), None),
        Err(FormWriteError::Form(FormError::SignedDocument))
    ));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    assert_eq!(std::fs::read(&src).unwrap(), original);
}

#[test]
fn signed_pdf_detection_and_form_handling() {
    // Shared core signal detects standard signed PDF, signed form PDF, and
    // /Perms-only signed PDF, and returns false on unsigned PDFs.
    assert!(has_signatures(&fixture::signed(), None).unwrap());
    assert!(!has_signatures(&fixture::forms(false), None).unwrap());
    assert!(!has_signatures(&fixture::structure(), None).unwrap());

    let perms_signed = perms_only_signed_fixture();
    assert!(has_signatures(&perms_signed, None).unwrap());
    // S3 page operations share the same signature signal.
    let rotated = pages::rotate(
        perms_signed,
        &[0],
        Rotation::Clockwise90,
        &mut OpControl::new(),
    )
    .unwrap();
    assert!(rotated.dropped.signatures);

    // Signed PDF with a fillable form field.
    let original = signed_form_fixture(None);
    assert!(has_signatures(&original, None).unwrap());

    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("signed-form.pdf");
    std::fs::write(&src, &original).unwrap();

    // Flattening a signed PDF is refused by default without writing anything.
    assert_eq!(
        flatten_form(&original, None),
        Err(FormError::SignedDocument)
    );
    assert!(matches!(
        flatten_form_to_file(&src, None, None),
        Err(FormWriteError::Form(FormError::SignedDocument))
    ));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    assert_eq!(std::fs::read(&src).unwrap(), original);

    // Filling without flattening saves incrementally, preserving the signed
    // source bytes as an exact prefix of the output copy while updating the field.
    let mut values = BTreeMap::new();
    values.insert(
        "note".into(),
        FormValue::Text("Updated incrementally".into()),
    );
    let filled = fill_form(&original, None, &values, FormFillOptions::default()).unwrap();
    assert!(
        filled.starts_with(&original),
        "incremental save on signed PDF must preserve original signed bytes as prefix"
    );
    let listed: BTreeMap<String, FormValue> = list_form_fields(&filled, None)
        .unwrap()
        .into_iter()
        .map(|f| (f.name, f.value))
        .collect();
    assert_eq!(
        listed.get("note"),
        Some(&FormValue::Text("Updated incrementally".into()))
    );

    let published_fill =
        fill_form_to_file(&src, None, &values, FormFillOptions::default(), None).unwrap();
    assert!(std::fs::read(&published_fill.path)
        .unwrap()
        .starts_with(&original));
    assert_eq!(std::fs::read(&src).unwrap(), original);

    // Flattening succeeds only when the caller explicitly opts in to
    // invalidating signatures; the original signed file remains untouched.
    let published_flat = fill_form_to_file(
        &src,
        None,
        &values,
        FormFillOptions {
            flatten: true,
            allow_invalidate_signatures: true,
        },
        None,
    )
    .unwrap();
    let flat_bytes = std::fs::read(&published_flat.path).unwrap();
    assert_eq!(lopdf_page_widget_count(&flat_bytes), 0);
    assert_eq!(std::fs::read(&src).unwrap(), original);
}

#[test]
fn text_readback_catches_maxlen_and_comb_truncation_in_memory_and_file() {
    let original = maxlen_and_comb_fixture();
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("maxlen.pdf");
    std::fs::write(&src, &original).unwrap();

    // Exceeding /MaxLen 5 on a regular text field fails in-memory fill_form
    // with ValueMismatch identifying the field.
    let mut too_long = BTreeMap::new();
    too_long.insert("code".into(), FormValue::Text("1234567890".into()));
    assert_eq!(
        fill_form(&original, None, &too_long, FormFillOptions::default()),
        Err(FormError::ValueMismatch {
            field: "code".into(),
            expected: FormValue::Text("1234567890".into()),
            actual: FormValue::Text("12345".into()),
        })
    );

    // File output fails with Form(ValueMismatch) before staging and writes nothing.
    let err =
        fill_form_to_file(&src, None, &too_long, FormFillOptions::default(), None).unwrap_err();
    assert!(
        matches!(
            err,
            FormWriteError::Form(FormError::ValueMismatch { ref field, .. }) if field == "code"
        ),
        "expected Form(ValueMismatch) for code, got {err:?}"
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    assert_eq!(std::fs::read(&src).unwrap(), original);

    // Exceeding /MaxLen 4 on a comb field is also caught in memory.
    let mut comb_too_long = BTreeMap::new();
    comb_too_long.insert("pin".into(), FormValue::Text("98765".into()));
    assert_eq!(
        fill_form(&original, None, &comb_too_long, FormFillOptions::default()),
        Err(FormError::ValueMismatch {
            field: "pin".into(),
            expected: FormValue::Text("98765".into()),
            actual: FormValue::Text("9876".into()),
        })
    );

    // Values within /MaxLen succeed cleanly.
    let mut valid = BTreeMap::new();
    valid.insert("code".into(), FormValue::Text("ABCDE".into()));
    valid.insert("pin".into(), FormValue::Text("9876".into()));
    let filled = fill_form(&original, None, &valid, FormFillOptions::default()).unwrap();
    let listed: BTreeMap<String, FormValue> = list_form_fields(&filled, None)
        .unwrap()
        .into_iter()
        .map(|f| (f.name, f.value))
        .collect();
    assert_eq!(listed.get("code"), Some(&FormValue::Text("ABCDE".into())));
    assert_eq!(listed.get("pin"), Some(&FormValue::Text("9876".into())));
}

#[test]
fn multi_select_list_readback_is_order_independent() {
    let original = multiselect_and_opt_pairs_fixture();
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("multiselect.pdf");
    std::fs::write(&src, &original).unwrap();

    // Pass selections in reverse option order (Russia before English).
    let mut values = BTreeMap::new();
    values.insert(
        "tags".into(),
        FormValue::List(vec!["Russia".into(), "English".into()]),
    );

    let filled = fill_form(&original, None, &values, FormFillOptions::default()).unwrap();
    let listed: BTreeMap<String, FormValue> = list_form_fields(&filled, None)
        .unwrap()
        .into_iter()
        .map(|f| (f.name, f.value))
        .collect();
    assert_eq!(
        listed.get("tags"),
        Some(&FormValue::List(vec!["English".into(), "Russia".into()]))
    );

    // File output with S2 post-condition readback also succeeds regardless of input order.
    let published =
        fill_form_to_file(&src, None, &values, FormFillOptions::default(), None).unwrap();
    assert_eq!(published.path, dir.path().join("multiselect (filled).pdf"));
    assert_eq!(std::fs::read(&src).unwrap(), original);
}

#[test]
fn choice_opt_pairs_use_display_labels_in_api_and_export_values_in_pdf() {
    let original = multiselect_and_opt_pairs_fixture();
    let fields: BTreeMap<String, FormField> = list_form_fields(&original, None)
        .unwrap()
        .into_iter()
        .map(|f| (f.name.clone(), f))
        .collect();

    // API exposes display labels for /Opt [[export label] ...] pairs.
    assert_eq!(
        fields["iso_country"].options,
        vec!["English", "Germany", "Israel"]
    );
    assert_eq!(
        fields["iso_country"].value,
        FormValue::Combo(Some("English".into()))
    );
    assert_eq!(
        fields["iso_langs"].options,
        vec!["English", "Germany", "Israel"]
    );

    // Filling by display label updates the PDF /V to the export value while
    // list_form_fields reads back the display label.
    let mut values = BTreeMap::new();
    values.insert(
        "iso_country".into(),
        FormValue::Combo(Some("Germany".into())),
    );
    values.insert(
        "iso_langs".into(),
        FormValue::List(vec!["Israel".into(), "Germany".into()]),
    );
    let filled = fill_form(&original, None, &values, FormFillOptions::default()).unwrap();

    let after: BTreeMap<String, FormValue> = list_form_fields(&filled, None)
        .unwrap()
        .into_iter()
        .map(|f| (f.name, f.value))
        .collect();
    assert_eq!(
        after.get("iso_country"),
        Some(&FormValue::Combo(Some("Germany".into())))
    );
    assert_eq!(
        after.get("iso_langs"),
        Some(&FormValue::List(vec!["Germany".into(), "Israel".into()]))
    );
    // Underlying PDF /V stores the export values ("de" and "de,il").
    assert_eq!(
        lopdf_field_value(&filled, "iso_country").as_deref(),
        Some("de")
    );
    assert_eq!(
        lopdf_field_value(&filled, "iso_langs").as_deref(),
        Some("de,il")
    );

    // Raw export value is rejected on non-editable choice fields (display-label contract).
    let mut raw_export = BTreeMap::new();
    raw_export.insert("iso_country".into(), FormValue::Combo(Some("de".into())));
    assert!(matches!(
        fill_form(&original, None, &raw_export, FormFillOptions::default()),
        Err(FormError::InvalidValue { ref field, .. }) if field == "iso_country"
    ));
}

#[test]
fn flatten_strips_stale_acroform_fields_and_need_appearances() {
    for need_appearances in [false, true] {
        let original = fixture::forms(need_appearances);
        let flattened = flatten_form(&original, None).unwrap();
        fixture::assert_readable_everywhere(&flattened);

        assert_eq!(lopdf_page_widget_count(&flattened), 0);
        assert!(list_form_fields(&flattened, None).unwrap().is_empty());

        let doc = Document::load_mem(&flattened).unwrap();
        let catalog = doc.catalog().unwrap();
        assert!(
            !catalog.has(b"AcroForm"),
            "need_appearances={need_appearances}: catalog must not retain stale /AcroForm after full flatten"
        );
        // No stale /Fields or /NeedAppearances left anywhere in /AcroForm.
        assert!(
            lopdf_field_value(&flattened, "name").is_none(),
            "need_appearances={need_appearances}: lopdf must report no form fields after flatten"
        );
    }
}

#[test]
fn unsupported_security_handler_maps_to_accurate_form_error() {
    let bytes = unsupported_security_fixture();
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("unsupported-sec.pdf");
    std::fs::write(&src, &bytes).unwrap();

    let expected = FormError::Unsupported(UnsupportedFormFeature::SecurityHandler);
    assert_eq!(list_form_fields(&bytes, None), Err(expected.clone()));

    let mut values = BTreeMap::new();
    values.insert("name".into(), FormValue::Text("Ada".into()));
    assert_eq!(
        fill_form(&bytes, None, &values, FormFillOptions::default()),
        Err(expected.clone())
    );
    assert_eq!(flatten_form(&bytes, None), Err(expected.clone()));

    let err = fill_form_to_file(&src, None, &values, FormFillOptions::default(), None).unwrap_err();
    assert!(
        matches!(
            err,
            FormWriteError::Form(FormError::Unsupported(
                UnsupportedFormFeature::SecurityHandler
            ))
        ),
        "expected Unsupported(SecurityHandler), got {err:?}"
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    assert_eq!(std::fs::read(&src).unwrap(), bytes);
}

#[test]
fn empty_fill_request_without_flatten_is_rejected_without_writing() {
    let original = fixture::forms(false);
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("form.pdf");
    std::fs::write(&src, &original).unwrap();

    assert_eq!(
        fill_form(
            &original,
            None,
            &BTreeMap::new(),
            FormFillOptions::default()
        ),
        Err(FormError::EmptyFillRequest)
    );
    let err = fill_form_to_file(
        &src,
        None,
        &BTreeMap::new(),
        FormFillOptions::default(),
        None,
    )
    .unwrap_err();
    assert!(
        matches!(err, FormWriteError::Form(FormError::EmptyFillRequest)),
        "expected EmptyFillRequest, got {err:?}"
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    assert_eq!(std::fs::read(&src).unwrap(), original);
}

#[test]
fn encrypted_acroform_password_and_permission_regressions() {
    let user_pw = SecretString::from("user-secret");
    let owner_pw = SecretString::from("owner-secret");
    let wrong_pw = SecretString::from("wrong-secret");

    // 1. Encrypted AcroForm allowing fill and modify.
    let full_perms = lopdf::Permissions::PRINTABLE
        | lopdf::Permissions::MODIFIABLE
        | lopdf::Permissions::COPYABLE;
    let encrypted = encrypted_form_fixture("user-secret", "owner-secret", full_perms);

    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("locked-form.pdf");
    std::fs::write(&src, &encrypted).unwrap();

    let mut values = BTreeMap::new();
    values.insert("name".into(), FormValue::Text("Encrypted Ada".into()));

    // Missing password -> NeedsPassword, writes nothing, source intact.
    assert_eq!(
        list_form_fields(&encrypted, None),
        Err(FormError::NeedsPassword)
    );
    assert!(matches!(
        fill_form_to_file(&src, None, &values, FormFillOptions::default(), None),
        Err(FormWriteError::Form(FormError::NeedsPassword))
    ));

    // Wrong password -> WrongPassword, writes nothing, source intact.
    assert_eq!(
        list_form_fields(&encrypted, Some(&wrong_pw)),
        Err(FormError::WrongPassword)
    );
    assert!(matches!(
        fill_form_to_file(
            &src,
            Some(&wrong_pw),
            &values,
            FormFillOptions::default(),
            None
        ),
        Err(FormWriteError::Form(FormError::WrongPassword))
    ));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    assert_eq!(std::fs::read(&src).unwrap(), encrypted);

    // Correct user password -> list and fill succeed, source stays intact,
    // output stays encrypted and carries the updated value.
    let fields = list_form_fields(&encrypted, Some(&user_pw)).unwrap();
    assert_eq!(fields.len(), fixture::FORM_FIELDS.len());

    let filled_out = fill_form_to_file(
        &src,
        Some(&user_pw),
        &values,
        FormFillOptions::default(),
        None,
    )
    .unwrap();
    assert_eq!(std::fs::read(&src).unwrap(), encrypted);
    let filled_bytes = std::fs::read(&filled_out.path).unwrap();
    assert_eq!(
        list_form_fields(&filled_bytes, None),
        Err(FormError::NeedsPassword),
        "filled copy of encrypted form must remain encrypted"
    );
    let filled_fields: BTreeMap<String, FormValue> =
        list_form_fields(&filled_bytes, Some(&user_pw))
            .unwrap()
            .into_iter()
            .map(|f| (f.name, f.value))
            .collect();
    assert_eq!(
        filled_fields.get("name"),
        Some(&FormValue::Text("Encrypted Ada".into()))
    );

    // Flatten encrypted form -> succeeds, stays encrypted, removes widgets and /AcroForm.
    let flat_out = flatten_form_to_file(&src, Some(&owner_pw), None).unwrap();
    assert_eq!(std::fs::read(&src).unwrap(), encrypted);
    let flat_bytes = std::fs::read(&flat_out.path).unwrap();
    assert_eq!(
        list_form_fields(&flat_bytes, None),
        Err(FormError::NeedsPassword),
        "flattened copy of encrypted form must remain encrypted"
    );
    assert!(list_form_fields(&flat_bytes, Some(&user_pw))
        .unwrap()
        .is_empty());
    let flat_doc = Document::load_mem_with_options(
        &flat_bytes,
        lopdf::LoadOptions::with_password("user-secret"),
    )
    .unwrap();
    assert!(flat_doc.was_encrypted());
    assert!(!flat_doc.catalog().unwrap().has(b"AcroForm"));

    // 2. Restricted permissions: user password cannot modify or fill forms.
    let restricted =
        encrypted_form_fixture("user-secret", "owner-secret", lopdf::Permissions::PRINTABLE);
    let rdir = tempfile::tempdir().unwrap();
    let rsrc = rdir.path().join("restricted-form.pdf");
    std::fs::write(&rsrc, &restricted).unwrap();

    assert!(matches!(
        fill_form_to_file(
            &rsrc,
            Some(&user_pw),
            &values,
            FormFillOptions::default(),
            None
        ),
        Err(FormWriteError::Form(FormError::PermissionDenied))
    ));
    assert!(matches!(
        flatten_form_to_file(&rsrc, Some(&user_pw), None),
        Err(FormWriteError::Form(FormError::PermissionDenied))
    ));
    assert_eq!(std::fs::read_dir(rdir.path()).unwrap().count(), 1);
    assert_eq!(std::fs::read(&rsrc).unwrap(), restricted);

    // Owner password on the same restricted file can still fill and flatten.
    let owner_fill = fill_form_to_file(
        &rsrc,
        Some(&owner_pw),
        &values,
        FormFillOptions::default(),
        None,
    )
    .unwrap();
    assert!(owner_fill.path.exists());
    assert_eq!(std::fs::read(&rsrc).unwrap(), restricted);
}
