use super::*;
use crate::fixture::{assert_readable_everywhere, hayro_render};
use crate::PdfDocument;
use image::{codecs::png::PngEncoder, ExtendedColorType, ImageEncoder};

const DRAWING: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 200">
  <defs>
    <linearGradient id="band" x1="0" y1="0" x2="1" y2="0">
      <stop offset="0" stop-color="#00ff00"/>
      <stop offset="1" stop-color="#0000ff"/>
    </linearGradient>
  </defs>
  <rect x="10" y="10" width="130" height="180" fill="#1f9d55"/>
  <circle cx="220" cy="80" r="60" fill="#f06040"/>
  <rect x="160" y="160" width="130" height="30" fill="url(#band)"/>
  <path d="M20 20 L130 180" stroke="#ffffff" stroke-width="6" stroke-linecap="round"/>
</svg>"##;

/// PDFium render of page 1 at one pixel per point, as RGB rows.
fn render(bytes: &[u8]) -> (PageSize, impl Fn(u32, u32) -> [u8; 3]) {
    let doc = PdfDocument::open(bytes.to_vec(), None).unwrap();
    assert_eq!(doc.sizes().len(), 1);
    let size = doc.sizes()[0];
    let bitmap = doc.render(0, size.width.round() as u32).unwrap();
    let width = bitmap.width;
    let pixel = move |x: u32, y: u32| {
        let at = ((y * width + x) * 4) as usize;
        let p = &bitmap.bgra[at..at + 4];
        [p[2], p[1], p[0]]
    };
    (size, pixel)
}

fn close(actual: [u8; 3], expected: [u8; 3]) -> bool {
    actual
        .iter()
        .zip(expected)
        .all(|(a, e)| (i16::from(*a) - i16::from(e)).abs() <= 6)
}

#[track_caller]
fn assert_colour(actual: [u8; 3], expected: [u8; 3]) {
    assert!(close(actual, expected), "{actual:?} != {expected:?}");
}

#[test]
fn page_matches_the_view_box_and_draws_vector_artwork() {
    let pdf = svg_to_pdf(DRAWING.as_bytes()).unwrap();
    assert_eq!(
        pdf.page,
        PageSize {
            width: 300.,
            height: 200.
        }
    );
    assert_readable_everywhere(&pdf.bytes);
    let (size, pixel) = render(&pdf.bytes);
    assert_eq!(size, pdf.page);
    assert_colour(pixel(120, 30), [0x1f, 0x9d, 0x55]);
    assert_colour(pixel(220, 80), [0xf0, 0x60, 0x40]);
    // Diagonal white stroke over the green rectangle (y down, as in the SVG).
    assert_colour(pixel(75, 100), [255, 255, 255]);
    // Outside all shapes.
    assert_colour(pixel(150, 100), [255, 255, 255]);
    assert_colour(pixel(290, 10), [255, 255, 255]);
    // The gradient runs from green on the left to blue on the right.
    let left = pixel(163, 175);
    let right = pixel(287, 175);
    assert!(left[1] > 200 && left[2] < 40, "{left:?}");
    assert!(right[2] > 200 && right[1] < 40, "{right:?}");

    // An independent reader sees the same artwork: it is drawn, not dropped.
    let hayro = hayro_render(&pdf.bytes, 0, 300).unwrap();
    let at = |x: u32, y: u32| {
        let i = ((y * hayro.width + x) * 4) as usize;
        [hayro.rgba[i], hayro.rgba[i + 1], hayro.rgba[i + 2]]
    };
    assert_colour(at(220, 80), [0xf0, 0x60, 0x40]);
    assert_colour(at(120, 30), [0x1f, 0x9d, 0x55]);

    // Vector content: path operators, no image XObject.
    let document = lopdf::Document::load_mem(&pdf.bytes).unwrap();
    let page = document.get_pages()[&1];
    let content = String::from_utf8(document.get_page_content(page)).unwrap();
    assert!(
        content.contains(" c\n") && content.contains("\nf\n"),
        "{content}"
    );
    assert!(!document
        .objects
        .values()
        .any(|object| matches!(object, Object::Stream(s) if s.dict.has_type(b"XObject"))));
}

#[test]
fn explicit_size_scales_the_view_box() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="150" height="100" viewBox="0 0 300 200">
        <rect x="150" y="0" width="150" height="200" fill="#0000ff"/></svg>"##;
    let pdf = svg_to_pdf(svg.as_bytes()).unwrap();
    assert_eq!(
        pdf.page,
        PageSize {
            width: 150.,
            height: 100.
        }
    );
    let (_, pixel) = render(&pdf.bytes);
    assert_colour(pixel(40, 50), [255, 255, 255]);
    assert_colour(pixel(110, 50), [0, 0, 255]);
}

#[test]
fn group_opacity_clip_paths_and_embedded_images_are_kept() {
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(&[255, 0, 0, 255].repeat(4), 2, 2, ExtendedColorType::Rgba8)
        .unwrap();
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 200 100">
          <clipPath id="left"><rect width="50" height="100"/></clipPath>
          <g opacity="0.5">
            <rect width="100" height="100" fill="#000000"/>
            <rect width="100" height="100" fill="#000000"/>
          </g>
          <rect x="100" width="100" height="100" fill="#0000ff" clip-path="url(#left)"/>
          <rect width="100" height="40" fill="#00ff00" clip-path="url(#left)"/>
          <image x="150" y="50" width="40" height="40" xlink:href="data:image/png;base64,{}"/>
        </svg>"##,
        base64(&png)
    );
    let pdf = svg_to_pdf(svg.as_bytes()).unwrap();
    let (_, pixel) = render(&pdf.bytes);
    // Two overlapping black rectangles at group opacity 0.5 stay 50 % grey.
    assert_colour(pixel(75, 70), [127, 127, 127]);
    // The clip removes the blue rectangle entirely (it lies outside x < 50)…
    assert_colour(pixel(120, 20), [255, 255, 255]);
    // …and cuts the green one at x = 50.
    assert_colour(pixel(20, 20), [0, 255, 0]);
    assert_colour(pixel(75, 20), [127, 127, 127]);
    // The data: URI image is drawn in its box.
    assert_colour(pixel(170, 70), [255, 0, 0]);
    assert_colour(pixel(170, 30), [255, 255, 255]);
}

#[test]
fn malformed_input_is_refused() {
    for input in [
        &b"<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"5\""[..],
        b"not xml at all",
        b"<html><body/></html>",
        b"\xff\xfe<svg/>",
    ] {
        let error = svg_to_pdf(input).unwrap_err();
        assert!(matches!(error, SvgError::Malformed(_)), "{error:?}");
        assert!(error.to_string().starts_with("Not a valid SVG"), "{error}");
    }
}

#[test]
fn every_external_reference_is_listed_and_none_is_followed() {
    let directory = tempfile::tempdir().unwrap();
    let local = directory.path().join("logo.png");
    std::fs::write(&local, b"not read").unwrap();
    let svg = format!(
        r##"<?xml-stylesheet href="https://example.invalid/sheet.css"?>
        <svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 10 10">
          <style>@import "theme.css"; rect {{ fill: url('https://example.invalid/paint.svg#p') }}</style>
          <image xlink:href="https://example.invalid/a.png" width="5" height="5"/>
          <image href="{}" width="5" height="5"/>
          <image href="file:///etc/hostname" width="5" height="5"/>
          <use href="other.svg#shape"/>
          <rect width="5" height="5" style="fill: url(http://example.invalid/x.svg#g)"/>
          <a href="https://example.invalid/link"><rect width="1" height="1" fill="url(#local)"/></a>
          <rect width="1" height="1" fill="url(#local)"/>
        </svg>"##,
        local.display()
    );
    let error = svg_to_pdf(svg.as_bytes()).unwrap_err();
    let SvgError::ExternalResources(list) = &error else {
        panic!("{error:?}");
    };
    assert_eq!(
        list,
        &[
            "https://example.invalid/sheet.css".to_owned(),
            "https://example.invalid/paint.svg#p".into(),
            "theme.css".into(),
            "https://example.invalid/a.png".into(),
            local.display().to_string(),
            "file:///etc/hostname".into(),
            "other.svg#shape".into(),
            "http://example.invalid/x.svg#g".into(),
        ]
    );
    let message = error.to_string();
    assert!(message.contains("does not fetch"), "{message}");
    assert!(message.contains("and 3 more"), "{message}");
    assert!(!message.contains("/link"), "{message}");
}

#[test]
fn a_reference_hidden_from_the_scan_still_cannot_read_a_file() {
    // usvg's resolver is the second line: drive it directly.
    let refused = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&refused);
    let mut options = usvg::Options::default();
    options.image_href_resolver.resolve_string = Box::new(move |href, _| {
        record.lock().unwrap().push(href.to_owned());
        None
    });
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg"><image href="x.png" width="1" height="1"/></svg>"#;
    Tree::from_str(svg, &options).unwrap();
    assert_eq!(*refused.lock().unwrap(), ["x.png"]);
}

#[test]
fn features_that_cannot_be_reproduced_are_listed() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
      <defs>
        <mask id="m"><rect width="5" height="5" fill="#fff"/></mask>
        <filter id="f"><feGaussianBlur stdDeviation="1"/></filter>
        <pattern id="p" width="2" height="2" patternUnits="userSpaceOnUse"><rect width="1" height="1"/></pattern>
        <linearGradient id="g" spreadMethod="repeat"><stop offset="0" stop-color="#000" stop-opacity="0.5"/><stop offset="1" stop-color="#fff"/></linearGradient>
      </defs>
      <rect width="5" height="5" mask="url(#m)"/>
      <rect width="5" height="5" filter="url(#f)"/>
      <rect width="5" height="5" fill="url(#p)"/>
      <rect width="5" height="5" fill="url(#g)"/>
    </svg>"##;
    let error = svg_to_pdf(svg.as_bytes()).unwrap_err();
    assert_eq!(
        error,
        SvgError::Unsupported(
            [
                "filters",
                "masks",
                "pattern fills",
                "repeating gradients",
                "transparent gradient stops"
            ]
            .map(str::to_owned)
            .to_vec()
        )
    );
}

#[test]
fn oversized_pages_are_refused() {
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="20000" height="10"><rect width="1" height="1"/></svg>"#;
    assert!(matches!(
        svg_to_pdf(svg.as_bytes()),
        Err(SvgError::PageSize { .. })
    ));
}

#[test]
fn published_next_to_the_svg_without_overwriting_and_input_unchanged() {
    use crate::{write_output, OutputCheck, OutputTarget};
    let directory = tempfile::tempdir().unwrap();
    let parent = directory.path().canonicalize().unwrap();
    let source = parent.join("Drawing.svg");
    std::fs::write(&source, DRAWING).unwrap();
    std::fs::write(parent.join("Drawing.pdf"), b"existing").unwrap();
    let before = std::fs::read(&source).unwrap();

    let pdf = svg_to_pdf(&std::fs::read(&source).unwrap()).unwrap();
    let check = OutputCheck::new()
        .expected_pages(1)
        .require_ink_every_page();
    let published = write_output(
        &source,
        &OutputTarget::NextTo("Drawing.pdf".into()),
        None,
        &pdf.bytes,
        check,
    )
    .unwrap();
    assert_eq!(published.path, parent.join("Drawing 2.pdf"));
    assert_eq!(
        std::fs::read(parent.join("Drawing.pdf")).unwrap(),
        b"existing"
    );
    assert_eq!(std::fs::read(&source).unwrap(), before);
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}
