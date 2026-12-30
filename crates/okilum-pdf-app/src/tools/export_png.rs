use super::{write_image_folder, Progress, ToolError, ToolInput, ToolOutcome};
use image::{codecs::png::PngEncoder, ExtendedColorType, ImageEncoder};
use okilum_pdf::{ExtractError, ExtractedImage, ImageFormat, ImageSink, PdfDocument};
use std::sync::atomic::{AtomicBool, Ordering};

/// PDFium page sizes are in points (72 per inch).
const PIXELS_PER_POINT: f32 = 2.0;

pub(super) fn run(
    input: ToolInput,
    progress: &Progress<'_>,
    cancel: &AtomicBool,
) -> Result<ToolOutcome, ToolError> {
    let source = input.source_path.ok_or(ToolError::NoDocument)?;
    progress(0, 1, "Reading PDF…".into());
    let bytes = crate::doc_worker::read_pdf(&source)
        .map_err(|error| ToolError::Io(format!("{}: {error}", source.display())))?;
    let document = PdfDocument::open(bytes, input.password.as_ref()).map_err(ToolError::Open)?;
    if document
        .encryption()
        .is_some_and(|info| !info.permissions.copy)
    {
        return Err(ToolError::Extract(ExtractError::CopyNotAllowed));
    }
    let pages = document.sizes().len();
    if pages == 0 {
        return Err(ToolError::PageSelection("This PDF has no pages to export."));
    }
    let (folder, _) = write_image_folder(&source, "pages", cancel, |sink| {
        for (index, size) in document.sizes().iter().enumerate() {
            if cancel.load(Ordering::Acquire) {
                return Err(ToolError::Cancelled);
            }
            let number = index + 1;
            progress(index, pages, format!("Rendering page {number}…"));
            let width = (size.width * PIXELS_PER_POINT).round() as u32;
            let bitmap = document
                .render(index, width)
                .ok_or_else(|| ToolError::Io(format!("Could not render page {number}.")))?;
            let rgb: Vec<u8> = bitmap
                .bgra
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|pixel| [pixel[2], pixel[1], pixel[0]])
                .collect();
            let mut bytes = Vec::new();
            PngEncoder::new(&mut bytes)
                .write_image(&rgb, bitmap.width, bitmap.height, ExtendedColorType::Rgb8)
                .map_err(|error| {
                    ToolError::Io(format!("Could not encode page {number}: {error}"))
                })?;
            sink.write_image(&ExtractedImage {
                name: format!("page-{number}.png"),
                format: ImageFormat::Png,
                width: bitmap.width,
                height: bitmap.height,
                has_alpha: false,
                bytes,
                pages: vec![index],
            })?;
            progress(number, pages, format!("Prepared page {number}"));
        }
        Ok(())
    })?;
    Ok(ToolOutcome::PagesExported { folder, pages })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{run_tool, ToolId};

    #[test]
    fn png_export_keeps_page_order_and_only_publishes_a_complete_folder() {
        let directory = tempfile::tempdir().unwrap();
        // The verified writer requires a canonical parent (macOS temp paths
        // can otherwise start with a symlink).
        let parent = directory.path().canonicalize().unwrap();
        let source = parent.join("Report.pdf");
        let original = okilum_pdf::fixture::pdf(&[
            (120.0, 150.0, [1.0, 0.0, 0.0]),
            (160.0, 130.0, [0.0, 0.0, 1.0]),
        ]);
        std::fs::write(&source, &original).unwrap();
        let input = || ToolInput {
            tool: ToolId::ExportPng,
            source_path: Some(source.clone()),
            all_paths: vec![],
            page_options: Default::default(),
            password: None,
            form: Default::default(),
            create: Default::default(),
            write_images_to_folder: true,
        };

        for cancel_at in [1, 2] {
            let cancel = AtomicBool::new(false);
            let outcome = run_tool(
                input(),
                &|done, _, _| {
                    if done == cancel_at {
                        cancel.store(true, Ordering::Release);
                    }
                },
                &cancel,
            );
            assert!(matches!(outcome, Err(ToolError::Cancelled)), "{outcome:?}");
            assert_eq!(std::fs::read_dir(&parent).unwrap().count(), 1);
        }
        let outcome = run_tool(input(), &|_, _, _| {}, &AtomicBool::new(false)).unwrap();
        let ToolOutcome::PagesExported { folder, pages } = outcome else {
            panic!("expected a PNG export");
        };
        assert_eq!(pages, 2);
        let first = image::open(folder.join("page-1.png")).unwrap().into_rgb8();
        let second = image::open(folder.join("page-2.png")).unwrap().into_rgb8();
        assert_eq!(first.dimensions(), (240, 300));
        assert_eq!(second.dimensions(), (320, 260));
        assert_eq!(first.get_pixel(2, 2).0, [255, 0, 0]);
        assert_eq!(second.get_pixel(2, 2).0, [0, 0, 255]);
        assert_eq!(std::fs::read(&source).unwrap(), original);
    }
}
