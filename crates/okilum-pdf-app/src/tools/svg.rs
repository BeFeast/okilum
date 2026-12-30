//! Convert one local SVG into a sibling one-page vector PDF (#3885).

use super::{Progress, ToolError, ToolInput, ToolOutcome};
use okilum_pdf::ops::svg::{svg_page_size, svg_to_pdf};
use okilum_pdf::{write_output, OutputCheck, OutputTarget};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub fn is_svg_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg") || ext.eq_ignore_ascii_case("svgz"))
}

/// `Drawing.svg` → `NextTo("Drawing.pdf")`; the writer adds " 2", " 3", … on
/// a collision and never replaces an existing file.
pub fn output_target(source: &Path) -> Result<OutputTarget, String> {
    let stem = source
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .ok_or_else(|| format!("{} has no usable file name", source.display()))?;
    Ok(OutputTarget::NextTo(format!("{stem}.pdf")))
}

pub(super) fn preview(source: &Path) -> Result<String, String> {
    let path = output_target(source)?
        .preview_path(source)
        .map_err(|error| error.to_string())?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("output.pdf");
    Ok(format!("Output: {name} next to the original"))
}

fn points(value: f32) -> String {
    let rounded = (value * 100.).round() / 100.;
    if rounded.fract() == 0. {
        format!("{rounded:.0}")
    } else {
        format!("{rounded}")
    }
}

pub(super) fn run(
    input: ToolInput,
    progress: &Progress<'_>,
    cancel: &AtomicBool,
) -> Result<ToolOutcome, ToolError> {
    let source = input.source_path.ok_or(ToolError::NoSvg)?;
    let target = output_target(&source).map_err(ToolError::Io)?;
    progress(0, 2, "Reading SVG…".into());
    // Read only: the SVG is never opened for writing.
    let bytes = std::fs::read(&source)
        .map_err(|error| ToolError::Io(format!("Could not read {}: {error}", source.display())))?;
    // The page the SVG asks for, read from its viewBox independently of the
    // converter, is what the published PDF must have.
    let expected = svg_page_size(&bytes).map_err(ToolError::Svg)?;
    let pdf = svg_to_pdf(&bytes).map_err(ToolError::Svg)?;
    if cancel.load(Ordering::Acquire) {
        return Err(ToolError::Cancelled);
    }
    progress(1, 2, "Verifying output…".into());
    let check = OutputCheck::new()
        .expected_pages(1)
        .require_ink_every_page()
        .with_cancel(cancel)
        .with_post_condition(move |verified| {
            let size = verified.document.sizes()[0];
            if (size.width - expected.width).abs() > 0.01
                || (size.height - expected.height).abs() > 0.01
            {
                return Err(format!(
                    "page is {} × {} pt, expected {} × {} pt",
                    size.width, size.height, expected.width, expected.height
                ));
            }
            Ok(())
        });
    let published = write_output(&source, &target, None, &pdf.bytes, check)?;
    progress(2, 2, "PDF created".into());
    Ok(ToolOutcome::PdfWritten {
        published,
        summary: format!(
            "SVG converted, page {} x {} pt",
            points(expected.width),
            points(expected.height)
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{run_tool, ToolId};
    use okilum_pdf::PdfDocument;

    const DRAWING: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 200">
        <circle cx="150" cy="100" r="80" fill="#f06040"/></svg>"##;

    fn input(source: &Path) -> ToolInput {
        ToolInput {
            tool: ToolId::SvgToPdf,
            source_path: Some(source.to_path_buf()),
            all_paths: vec![],
            page_options: Default::default(),
            password: None,
            form: Default::default(),
            create: Default::default(),
            write_images_to_folder: false,
        }
    }

    fn run(source: &Path) -> Result<ToolOutcome, ToolError> {
        run_tool(input(source), &|_, _, _| {}, &AtomicBool::new(false))
    }

    fn entries(directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn converts_next_to_the_svg_without_overwriting_or_touching_the_input() {
        let directory = tempfile::tempdir().unwrap();
        let parent = directory.path().canonicalize().unwrap();
        let source = parent.join("Drawing.svg");
        std::fs::write(&source, DRAWING).unwrap();
        std::fs::write(parent.join("Drawing.pdf"), b"Existing output").unwrap();

        let ToolOutcome::PdfWritten { published, summary } = run(&source).unwrap() else {
            panic!("expected a PDF");
        };
        assert_eq!(published.path, parent.join("Drawing 2.pdf"));
        assert_eq!(published.pages, 1);
        assert_eq!(summary, "SVG converted, page 300 x 200 pt");
        assert_eq!(std::fs::read(&source).unwrap(), DRAWING.as_bytes());
        assert_eq!(
            std::fs::read(parent.join("Drawing.pdf")).unwrap(),
            b"Existing output"
        );
        let pdf = PdfDocument::open(std::fs::read(&published.path).unwrap(), None).unwrap();
        assert_eq!(pdf.sizes().len(), 1);
        assert_eq!((pdf.sizes()[0].width, pdf.sizes()[0].height), (300., 200.));
        assert_eq!(
            entries(&parent),
            ["Drawing 2.pdf", "Drawing.pdf", "Drawing.svg"]
        );
    }

    #[test]
    fn malformed_and_remote_svgs_publish_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let parent = directory.path().canonicalize().unwrap();
        let broken = parent.join("Broken.svg");
        let remote = parent.join("Remote.svg");
        std::fs::write(&broken, "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect").unwrap();
        let remote_svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <rect width="10" height="10"/><image href="https://example.invalid/logo.png" width="5" height="5"/></svg>"#;
        std::fs::write(&remote, remote_svg).unwrap();

        let error = run(&broken).unwrap_err().to_string();
        assert!(error.starts_with("Not a valid SVG"), "{error}");
        let error = run(&remote).unwrap_err().to_string();
        assert!(
            error.contains("external resource")
                && error.contains("https://example.invalid/logo.png"),
            "{error}"
        );
        assert_eq!(entries(&parent), ["Broken.svg", "Remote.svg"]);
        assert_eq!(std::fs::read(&remote).unwrap(), remote_svg.as_bytes());
    }

    #[test]
    fn preview_names_the_sibling_pdf() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("Logo.SVG");
        assert!(is_svg_path(&source));
        assert!(!is_svg_path(&directory.path().join("Logo.png")));
        assert_eq!(
            preview(&source).unwrap(),
            "Output: Logo.pdf next to the original"
        );
        std::fs::write(directory.path().join("Logo.pdf"), b"x").unwrap();
        assert_eq!(
            preview(&source).unwrap(),
            "Output: Logo 2.pdf next to the original"
        );
    }
}
