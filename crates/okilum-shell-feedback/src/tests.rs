use super::*;
use serde_json::json;

#[test]
fn report_markdown_includes_description_kind_and_metadata_table() {
    let markdown = report_markdown(&BundleInput {
        description: "Export acceptance line".into(),
        kind: "bug",
        metadata: json!({"version": "1.0", "build": "42"}),
        screenshot: None,
        video_source: None,
        video_name: None,
        diagnostics_text: None,
    });
    assert!(markdown.contains("Export acceptance line"));
    assert!(markdown.contains("## Kind"));
    assert!(markdown.contains("bug"));
    assert!(markdown.contains("| version | 1.0 |"));
}

#[test]
fn diagnostics_json_matches_log_attachment_text() {
    let body = diagnostics_json("alpha\nbeta");
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["format"], "okilum.feedback-diagnostics/1");
    assert_eq!(value["log"], "alpha\nbeta");
}

#[test]
fn write_bundle_creates_report_diagnostics_and_screenshot() {
    let temp = tempfile::tempdir().unwrap();
    let screenshot = vec![1, 2, 3, 4];
    let result = write_bundle(
        temp.path(),
        &BundleInput {
            description: "offline".into(),
            kind: "fr",
            metadata: json!({"channel": "beta"}),
            screenshot: Some(screenshot.clone()),
            video_source: None,
            video_name: None,
            diagnostics_text: Some("diag line".into()),
        },
    )
    .unwrap();
    assert!(result.report_dir.is_dir());
    assert_eq!(
        std::fs::read(result.report_dir.join("screenshot.png")).unwrap(),
        screenshot
    );
    assert!(result.report_dir.join("report.md").is_file());
    let diagnostics: serde_json::Value =
        serde_json::from_slice(&std::fs::read(result.report_dir.join("diagnostics.json")).unwrap())
            .unwrap();
    assert_eq!(diagnostics["log"], "diag line");
}
