use super::*;
use ::core::prelude::v1::test;

#[gpui::test]
fn data_view_2669_native_xml_and_text_are_admitted_and_editable_but_har_is_not(
    cx: &mut TestAppContext,
) {
    let fixture = tempfile::tempdir().unwrap();
    for (name, text) in [
        ("data.xml", "<root><child>value</child></root>"),
        ("note.txt", "literal **text**"),
    ] {
        std::fs::write(fixture.path().join(name), text).unwrap();
        assert!(eligible(name));
        assert!(reader_open::OpenIntent::validate(&fixture.path().join(name), None, None).is_ok());
    }
    // #2887: XML (and its XSD/XSL siblings) edit like YAML and TOML.
    for name in ["data.xml", "schema.XSD", "style.xsl", "note.txt"] {
        assert!(reader_delimited::editable(name), "{name}");
    }
    assert!(!reader_delimited::editable("capture.har")); // HAR stays read-only.
    cx.update(crate::test_init);
}

#[gpui::test]
fn data_view_2669_native_standalone_xml_mounts_a_preview_without_markdown_and_edits_on_request(
    cx: &mut TestAppContext,
) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let source = "<root><value>read-only</value></root>\n";
    let path = root.join("data.xml");
    std::fs::write(&path, source).unwrap();
    cx.update(crate::test_init);
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let entity = cx.new(|cx| {
            Reader::new(
                Opts {
                    open_path: Some(path.clone()),
                    single_file: true,
                    index_dir: Some(fixture.path().join("index")),
                    session_directory: Some(fixture.path().join("state")),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        reader = Some(entity.clone());
        Root::new(entity, window, cx)
    });
    let reader = reader.unwrap();
    visual.run_until_parked();
    reader.update_in(visual, |reader, _window, cx| {
        assert!(reader.single_file);
        assert_eq!(reader.selected_file(), "data.xml");
        let input = reader
            .code_view_input(cx)
            .expect("direct XML is not projected as Markdown");
        assert_eq!(input.read(cx).value().as_ref(), source);
        assert!(
            !input.read(cx).is_editable(),
            "the preview itself is read-only"
        );
        assert!(reader.pane.editing.is_none());
        assert!(reader.code_file_editable(cx), "#2887: XML is editable");
        reader.record_usable_document(cx);
    });
    // Entering and leaving Edit without typing never writes the file.
    reader.update_in(visual, |reader, window, cx| {
        reader.toggle_source(window, cx)
    });
    visual.run_until_parked();
    reader.update_in(visual, |reader, window, cx| {
        assert!(
            reader.pane.editing.is_some(),
            "Edit opens for a standalone XML file"
        );
        reader.toggle_source(window, cx);
    });
    visual.run_until_parked();
    reader.read_with(visual, |reader, _| assert!(reader.pane.editing.is_none()));
    assert_eq!(std::fs::read(&path).unwrap(), source.as_bytes());
}
