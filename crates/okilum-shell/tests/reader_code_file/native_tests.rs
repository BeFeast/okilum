use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_file_viewer_fixture::{self as harness, Launch};
use okilum_shell_viewers::reader_code_file::eligible;
use okilum_shell_viewers::reader_delimited;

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
        assert!(harness::validate_open_intent(&fixture.path().join(name)));
    }
    // #2887: XML (and its XSD/XSL siblings) edit like YAML and TOML.
    for name in ["data.xml", "schema.XSD", "style.xsl", "note.txt"] {
        assert!(reader_delimited::editable(name), "{name}");
    }
    assert!(!reader_delimited::editable("capture.har")); // HAR stays read-only.
    cx.update(harness::test_init);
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
    cx.update(harness::test_init);
    let (reader, visual) = harness::open(
        cx,
        Launch {
            open_path: Some(path.clone()),
            single_file: true,
            index_dir: Some(fixture.path().join("index")),
            session_directory: Some(fixture.path().join("state")),
            ..Launch::default()
        },
    );
    visual.run_until_parked();
    reader.update(visual, |reader| {
        assert!(reader.single_file());
        assert_eq!(reader.selected_file(), "data.xml");
        let input = reader
            .code_view_input()
            .expect("direct XML is not projected as Markdown");
        assert_eq!(input.read(reader.cx()).value().as_ref(), source);
        assert!(
            !input.read(reader.cx()).is_editable(),
            "the preview itself is read-only"
        );
        assert!(reader.editing_input().is_none());
        assert!(reader.code_file_editable(), "#2887: XML is editable");
        reader.record_usable_document();
    });
    // Entering and leaving Edit without typing never writes the file.
    reader.update(visual, |reader| reader.toggle_source());
    visual.run_until_parked();
    reader.update(visual, |reader| {
        assert!(
            reader.editing_input().is_some(),
            "Edit opens for a standalone XML file"
        );
        reader.toggle_source();
    });
    visual.run_until_parked();
    reader.read_with(visual, |reader| assert!(reader.editing_input().is_none()));
    assert_eq!(std::fs::read(&path).unwrap(), source.as_bytes());
}
