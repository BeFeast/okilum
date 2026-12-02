//! Image extraction and image copy over the S1 image fixture (#3376).

use crate::fixture;
use crate::images::jpeg_frame;
use crate::*;
use ::core::prelude::v1::test;
use lopdf::{Document, Object};

fn extracted() -> ExtractedImages {
    let document = PdfDocument::open(fixture::images(), None).unwrap();
    document.extract_images().unwrap()
}

fn rgba(image: &ExtractedImage) -> image::RgbaImage {
    let format = match image.format {
        ImageFormat::Jpeg => image::ImageFormat::Jpeg,
        ImageFormat::Png => image::ImageFormat::Png,
    };
    image::load_from_memory_with_format(&image.bytes, format)
        .unwrap()
        .into_rgba8()
}

fn centre(image: &ExtractedImage) -> [u8; 4] {
    rgba(image).get_pixel(image.width / 2, image.height / 2).0
}

fn close(actual: [u8; 3], expected: [u8; 3], tolerance: u8) -> bool {
    actual
        .iter()
        .zip(expected)
        .all(|(a, e)| a.abs_diff(e) <= tolerance)
}

/// The PNG whose centre has `colour` (within a few levels).
fn png_with(images: &ExtractedImages, colour: [u8; 3]) -> &ExtractedImage {
    let found: Vec<_> = images
        .images
        .iter()
        .filter(|image| image.format == ImageFormat::Png)
        .filter(|image| close(centre(image)[..3].try_into().unwrap(), colour, 16))
        .collect();
    assert_eq!(found.len(), 1, "one PNG with centre {colour:?}");
    found[0]
}

/// Raw bytes of the fixture's image XObject with this filter and colour space.
fn fixture_stream(filter: &[u8], space: &[u8]) -> Vec<u8> {
    let document = Document::load_mem(&fixture::images()).unwrap();
    let streams: Vec<_> = document
        .objects
        .values()
        .filter_map(|object| object.as_stream().ok())
        .filter(|stream| {
            let name = |key: &[u8]| stream.dict.get(key).and_then(Object::as_name).ok();
            name(b"Subtype") == Some(b"Image")
                && name(b"Filter") == Some(filter)
                && name(b"ColorSpace") == Some(space)
        })
        .collect();
    assert_eq!(streams.len(), 1);
    streams[0].content.clone()
}

#[test]
fn enumerates_every_placement_including_the_form_xobject_image() {
    let images = extracted();
    assert_eq!(images.placements, fixture::IMAGE_FIXTURE.len());
    assert!(images.skipped.is_empty(), "{:?}", images.skipped);
    assert_eq!(images.images.len(), 7, "eight placements, one image twice");
    // `ImInner` is reachable only through the Form XObject `/Fx`.
    let inner = png_with(&images, [255, 128, 0]);
    assert_eq!((inner.width, inner.height), (32, 32));
    assert_eq!(inner.pages, vec![0]);
    // The inline image (8×8, magenta).
    let inline = png_with(&images, [255, 0, 255]);
    assert_eq!((inline.width, inline.height), (8, 8));
    let names: std::collections::BTreeSet<_> = images
        .images
        .iter()
        .map(|image| image.name.as_str())
        .collect();
    assert_eq!(names.len(), images.images.len(), "unique names");
    assert!(names.iter().all(|name| name.starts_with("page-1-image-")));
}

#[test]
fn dct_passes_through_byte_identical() {
    let images = extracted();
    let jpegs: Vec<_> = images
        .images
        .iter()
        .filter(|image| image.format == ImageFormat::Jpeg)
        .collect();
    assert_eq!(jpegs.len(), 1, "only the RGB JPEG passes through");
    let jpeg = jpegs[0];
    assert_eq!(jpeg.bytes, fixture_stream(b"DCTDecode", b"DeviceRGB"));
    assert!(jpeg.name.ends_with(".jpg"));
    assert_eq!((jpeg.width, jpeg.height, jpeg.has_alpha), (32, 32, false));
}

#[test]
fn soft_mask_becomes_png_alpha() {
    let images = extracted();
    let alpha = png_with(&images, [0, 160, 0]);
    assert!(alpha.has_alpha);
    let pixels = rgba(alpha);
    assert_eq!(pixels.dimensions(), (32, 32));
    for x in [0, 10, 20, 31] {
        for y in [0, 16, 31] {
            let [r, g, b, a] = pixels.get_pixel(x, y).0;
            assert!(close([r, g, b], [0, 160, 0], 3), "colour at {x},{y}");
            let expected = (64 + x * 6) as u8;
            assert!(
                a.abs_diff(expected) <= 3,
                "alpha {a} at {x},{y}, want {expected}"
            );
        }
    }
    // Control: opaque images carry no alpha channel.
    let opaque = png_with(&images, [0, 0, 255]);
    assert!(!opaque.has_alpha);
    assert_eq!(rgba(opaque).get_pixel(0, 0).0[3], 255);
}

#[test]
fn cmyk_jpeg_is_converted_to_rgb_png() {
    let images = extracted();
    // Both PDFium and hayro draw the fixture's CMYK cyan as rgb(0, 174, 239).
    let cyan = png_with(&images, [0, 174, 239]);
    assert!(!cyan.has_alpha);
    let pixels = rgba(cyan);
    assert!(pixels.pixels().all(|pixel| close(
        pixel.0[..3].try_into().unwrap(),
        [0, 174, 239],
        16
    )));
    // Negative control: the raw CMYK stream read as an ordinary JPEG is not
    // that cyan (inverted Adobe CMYK without the PDF's /Decode).
    let raw = fixture_stream(b"DCTDecode", b"DeviceCMYK");
    assert_eq!(jpeg_frame(&raw).unwrap().components, 4);
    assert!(!images.images.iter().any(|image| image.bytes == raw));
}

#[test]
fn one_bit_image_keeps_its_checkerboard() {
    let images = extracted();
    let bits: Vec<_> = images
        .images
        .iter()
        .filter(|image| {
            let pixels = rgba(image);
            image.width == 32
                && pixels.get_pixel(0, 0).0[0] < 30
                && pixels.get_pixel(4, 0).0[0] > 225
        })
        .collect();
    assert_eq!(bits.len(), 1);
    let pixels = rgba(bits[0]);
    // Rows 0–3 are 0x0F (black then white), rows 4–7 are 0xF0.
    assert!(pixels.get_pixel(0, 4).0[0] > 225);
    assert!(pixels.get_pixel(4, 4).0[0] < 30);
}

struct Recorder(Vec<String>);

impl ImageSink for Recorder {
    type Error = std::convert::Infallible;
    fn write_image(&mut self, image: &ExtractedImage) -> Result<(), Self::Error> {
        self.0.push(image.name.clone());
        Ok(())
    }
}

#[test]
fn duplicates_are_written_once() {
    let images = extracted();
    let mut sink = Recorder(Vec::new());
    assert_eq!(images.write_to(&mut sink).unwrap(), 7);
    assert_eq!(sink.0.len(), 7);
    let jpeg = images
        .images
        .iter()
        .find(|image| image.format == ImageFormat::Jpeg)
        .unwrap();
    assert_eq!(jpeg.pages, vec![0, 0], "both placements are recorded");
    assert_eq!(sink.0.iter().filter(|name| **name == jpeg.name).count(), 1);
}

#[test]
fn extraction_leaves_page_rendering_unchanged() {
    let document = PdfDocument::open(fixture::images(), None).unwrap();
    let before = document.render(0, 612).unwrap().bgra;
    assert!(!document.extract_images().unwrap().images.is_empty());
    assert_eq!(document.render(0, 612).unwrap().bgra, before);
}

#[test]
fn clipboard_data_is_rgba_of_the_image() {
    let images = extracted();
    let alpha = png_with(&images, [0, 160, 0]);
    let data = clipboard_image(alpha).unwrap();
    assert_eq!((data.width, data.height), (32, 32));
    assert_eq!(data.bytes.len(), 32 * 32 * 4);
    assert_eq!(data.bytes.as_ref(), rgba(alpha).as_raw().as_slice());
    let x = 20;
    assert!(data.bytes[x * 4 + 3].abs_diff((64 + x * 6) as u8) <= 3);

    let jpeg = images
        .images
        .iter()
        .find(|image| image.format == ImageFormat::Jpeg)
        .unwrap();
    let data = clipboard_image(jpeg).unwrap();
    assert_eq!((data.width, data.height), (32, 32));
    assert!(data
        .bytes
        .as_chunks::<4>()
        .0
        .iter()
        .all(|pixel| pixel[3] == 255));
    // Red→yellow ramp: red stays high, green rises left to right.
    assert!(data.bytes[0] > 230 && data.bytes[31 * 4 + 1] > 200 && data.bytes[1] < 40);

    let broken = ExtractedImage {
        bytes: b"not a png".to_vec(),
        ..alpha.clone()
    };
    assert!(matches!(
        clipboard_image(&broken),
        Err(CopyError::Decode(_))
    ));
}

#[test]
fn jpeg_frame_reads_the_sof_header() {
    let rgb = fixture_stream(b"DCTDecode", b"DeviceRGB");
    let frame = jpeg_frame(&rgb).unwrap();
    assert_eq!((frame.width, frame.height, frame.components), (32, 32, 3));
    assert_eq!(jpeg_frame(b"\x89PNG\r\n"), None);
    assert_eq!(jpeg_frame(&rgb[..20]), None, "truncated before the frame");
}

#[test]
fn copy_targets_the_image_at_display_coordinates() {
    let document = PdfDocument::open(fixture::images(), None).unwrap();
    let hit = |x: f32, y: f32| document.image_at(0, x / 612., (792. - y) / 792.).unwrap();
    let jpeg = hit(108., 636.).unwrap();
    assert_eq!(jpeg.bytes, fixture_stream(b"DCTDecode", b"DeviceRGB"));
    // Form matrix and its child image matrix must both be applied.
    let nested = hit(324., 516.).unwrap();
    assert!(close(
        centre(&nested)[..3].try_into().unwrap(),
        [255, 128, 0],
        16
    ));
    assert!(hit(270., 516.).is_none(), "space between images");
}
