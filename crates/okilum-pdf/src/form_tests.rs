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
        let filled = fill_form(&original, None, &values, FormFillOptions { flatten: false })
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

        let flattened = fill_form(&original, None, &values, FormFillOptions { flatten: true })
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
        assert_eq!(
            fill_form(&bytes, None, &BTreeMap::new(), FormFillOptions::default()),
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
        let err = fill_form_to_file(
            &src,
            None,
            &BTreeMap::new(),
            FormFillOptions::default(),
            None,
        )
        .unwrap_err();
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
    assert!(matches!(
        fill_form_to_file(
            &bad_src,
            None,
            &BTreeMap::new(),
            FormFillOptions::default(),
            None
        ),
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
