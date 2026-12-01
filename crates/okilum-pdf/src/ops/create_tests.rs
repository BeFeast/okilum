use super::*;
use crate::fixture::{
    assert_readable_everywhere, hayro_render, readable_everywhere,
    readable_everywhere_with_blank_pages,
};
use crate::{write_output, OutputCheck, OutputTarget, PdfDocument};
use image::{codecs::png::PngEncoder, codecs::webp::WebPEncoder, ExtendedColorType, ImageEncoder};
use lopdf::Document;

fn jpeg() -> Vec<u8> {
    let mut bytes = Vec::new();
    jpeg_encoder::Encoder::new(&mut bytes, 90)
        .encode(
            &[180, 30, 20].repeat(80 * 40),
            80,
            40,
            jpeg_encoder::ColorType::Rgb,
        )
        .unwrap();
    bytes
}

#[test]
fn original_size_preserves_jpeg_stream_and_adds_margins() {
    let jpeg = jpeg();
    let bytes = from_images(&[ImageSource(&jpeg)], PageFit::OriginalSize { margin: 10. }).unwrap();
    assert_eq!(assert_readable_everywhere(&bytes).pages, 1);
    let doc = PdfDocument::open(bytes.clone(), None).unwrap();
    assert_eq!(
        doc.sizes(),
        &[PageSize {
            width: 100.,
            height: 60.
        }]
    );

    let parsed = Document::load_mem(&bytes).unwrap();
    let images: Vec<_> = parsed
        .objects
        .values()
        .filter_map(|object| object.as_stream().ok())
        .filter(|stream| {
            matches!(
                stream.dict.get(b"Subtype").and_then(|obj| obj.as_name()),
                Ok(b"Image")
            )
        })
        .collect();
    assert_eq!(images.len(), 1);
    assert_eq!(
        images[0]
            .dict
            .get(b"Filter")
            .and_then(|obj| obj.as_name())
            .unwrap(),
        b"DCTDecode"
    );
    assert_eq!(images[0].content, jpeg);
}

fn raster(webp: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut pixels = [20, 100, 180, 255].repeat(80 * 40);
    for row in pixels.as_chunks_mut::<{ 80 * 4 }>().0 {
        for alpha in row[..40 * 4].iter_mut().skip(3).step_by(4) {
            *alpha = 0;
        }
    }
    if webp {
        WebPEncoder::new_lossless(&mut bytes)
            .write_image(&pixels, 80, 40, ExtendedColorType::Rgba8)
            .unwrap();
    } else {
        PngEncoder::new(&mut bytes)
            .write_image(&pixels, 80, 40, ExtendedColorType::Rgba8)
            .unwrap();
    }
    bytes
}

#[test]
fn png_and_webp_fit_paper_with_aspect_ratio_and_transparency() {
    let png = raster(false);
    let webp = raster(true);
    let bytes = create_pdf(&[
        PageSource::Image(ImageSource(&png), PageFit::A4 { margin: 36. }),
        PageSource::Image(ImageSource(&webp), PageFit::Letter { margin: 36. }),
    ])
    .unwrap();
    assert_eq!(assert_readable_everywhere(&bytes).pages, 2);
    let doc = PdfDocument::open(bytes.clone(), None).unwrap();
    let sizes = doc.sizes();
    assert!((sizes[0].width - 595.276).abs() < 0.01);
    assert!((sizes[0].height - 841.89).abs() < 0.01);
    assert_eq!(
        sizes[1],
        PageSize {
            width: 612.,
            height: 792.
        }
    );
    for (index, size) in sizes.iter().enumerate() {
        let rendered = hayro_render(&bytes, index, 200).unwrap();
        let halfway = rendered.height / 2;
        assert_eq!(rendered.pixel(100 - 20, halfway), [255; 4]);
        assert_eq!(rendered.pixel(125, halfway), [20, 100, 180, 255]);
        let right_margin = (200. * 36. / size.width).round() as u32;
        assert_eq!(rendered.pixel(200 - right_margin + 2, halfway), [255; 4]);
        let image_half_height = (200. * (size.width - 72.) / size.width / 4.).round() as u32;
        assert_eq!(
            rendered.pixel(125, halfway - image_half_height + 2),
            [20, 100, 180, 255]
        );
        assert_eq!(
            rendered.pixel(125, halfway - image_half_height - 2),
            [255; 4]
        );
    }
}

#[test]
fn mixed_document_publishes_via_safe_output_with_intentionally_blank_page() {
    let jpeg = jpeg();
    let blank = PageSize {
        width: 300.,
        height: 400.,
    };
    let bytes = create_pdf(&[
        PageSource::Blank(blank),
        PageSource::Image(ImageSource(&jpeg), PageFit::OriginalSize { margin: 0. }),
    ])
    .unwrap();
    let input = tempfile::tempdir().unwrap();
    // macOS's temp directory is under /var, which is itself a symlink.
    #[cfg(unix)]
    let anchor = input.path().canonicalize().unwrap().join("new.pdf");
    #[cfg(windows)]
    let anchor = input.path().join("new.pdf");
    let receipt = write_output(
        &anchor,
        &OutputTarget::NextTo("new.pdf".into()),
        None,
        &bytes,
        OutputCheck::new()
            .expected_pages(2)
            .with_post_condition(|pdf| {
                (pdf.document.sizes()[0] == blank && pdf.page_ink[0] == 0 && pdf.page_ink[1] > 0)
                    .then_some(())
                    .ok_or_else(|| "unexpected blank or nonblank page".into())
            }),
    )
    .unwrap();
    assert_eq!(receipt.path, anchor);
    assert_eq!(receipt.pages, 2);
    let saved = std::fs::read(&receipt.path).unwrap();
    assert_eq!(saved, bytes);
    let readback = readable_everywhere_with_blank_pages(&saved, &[0]).unwrap();
    assert_eq!(readback.pages, 2);
    assert!(readable_everywhere(&saved).is_err());
    assert!(readable_everywhere_with_blank_pages(&saved, &[0, 1]).is_err());
}

#[test]
fn cancellation_between_pages_returns_no_pdf() {
    let pages = [PageSource::Blank(PageSize {
        width: 100.,
        height: 100.,
    }); 3];
    let cancelled = AtomicBool::new(false);
    let mut events = Vec::new();
    let result = create_pdf_with_progress(&pages, &cancelled, |done, total| {
        events.push((done, total));
        cancelled.store(true, Ordering::Relaxed);
    });
    assert!(matches!(result, Err(CreateError::Cancelled)));
    assert_eq!(events, [(1, 3)]);
}

#[test]
fn rejects_empty_invalid_layout_and_unsupported_input() {
    assert!(matches!(create_pdf(&[]), Err(CreateError::Empty)));
    assert!(matches!(
        create_pdf(&[PageSource::Blank(PageSize {
            width: f32::NAN,
            height: 100.
        })]),
        Err(CreateError::InvalidLayout { page: 0 })
    ));
    let jpeg = jpeg();
    assert!(matches!(
        from_images(&[ImageSource(&jpeg)], PageFit::Letter { margin: 306. }),
        Err(CreateError::InvalidLayout { page: 0 })
    ));
    assert!(matches!(
        from_images(
            &[ImageSource(b"not an image")],
            PageFit::Letter { margin: 0. }
        ),
        Err(CreateError::UnsupportedImage { page: 0 })
    ));
    assert!(matches!(
        from_images(&[ImageSource(&jpeg[..20])], PageFit::Letter { margin: 0. }),
        Err(CreateError::UnreadableImage { page: 0 })
    ));
}
