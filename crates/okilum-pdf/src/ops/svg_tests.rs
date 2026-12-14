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
fn the_view_box_sets_the_page_even_with_a_width_and_height() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100" viewBox="0 0 100 50">
        <rect x="50" y="0" width="50" height="50" fill="#0000ff"/></svg>"##;
    let expected = PageSize {
        width: 100.,
        height: 50.,
    };
    assert_eq!(svg_page_size(svg.as_bytes()).unwrap(), expected);
    let pdf = svg_to_pdf(svg.as_bytes()).unwrap();
    assert_eq!(pdf.page, expected);
    let (size, pixel) = render(&pdf.bytes);
    assert_eq!(size, expected);
    assert_colour(pixel(25, 25), [255, 255, 255]);
    assert_colour(pixel(75, 25), [0, 0, 255]);

    // A viewBox origin moves its corner to the page corner.
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="3in" viewBox="10 20 100 50">
        <rect x="10" y="20" width="20" height="20" fill="#0000ff"/></svg>"##;
    let pdf = svg_to_pdf(svg.as_bytes()).unwrap();
    assert_eq!(pdf.page, expected);
    let (_, pixel) = render(&pdf.bytes);
    assert_colour(pixel(5, 5), [0, 0, 255]);
    assert_colour(pixel(25, 25), [255, 255, 255]);
}

#[test]
fn without_a_view_box_the_width_and_height_set_the_page() {
    for (svg, width, height) in [
        (
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="2in" height="96px"><rect width="9" height="9"/></svg>"#,
            192.,
            96.,
        ),
        (
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="30"><rect width="9" height="9"/></svg>"#,
            40.,
            30.,
        ),
    ] {
        let page = PageSize { width, height };
        assert_eq!(svg_page_size(svg.as_bytes()).unwrap(), page, "{svg}");
        assert_eq!(svg_to_pdf(svg.as_bytes()).unwrap().page, page, "{svg}");
    }
    // No declared size: usvg would size the page from the content, so refuse.
    for svg in [
        r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="9" height="9"/></svg>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="50%" height="20"><rect width="9" height="9"/></svg>"#,
    ] {
        assert!(
            matches!(svg_page_size(svg.as_bytes()), Err(SvgError::Malformed(_))),
            "{svg}"
        );
        assert!(
            matches!(svg_to_pdf(svg.as_bytes()), Err(SvgError::Malformed(_))),
            "{svg}"
        );
    }
}

#[test]
fn svgz_is_inflated_with_a_hard_cap() {
    use flate2::{write::GzEncoder, Compression};
    use std::io::Write;
    let gzip = |bytes: &[u8]| {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    };
    let pdf = svg_to_pdf(&gzip(DRAWING.as_bytes())).unwrap();
    assert_eq!(pdf.page.width, 300.);

    // 33 MiB of whitespace after a valid start: refused before parsing.
    let mut bomb = b"<svg xmlns=\"http://www.w3.org/2000/svg\">".to_vec();
    bomb.resize(33 << 20, b' ');
    let compressed = gzip(&bomb);
    assert!(compressed.len() < 1 << 20);
    for result in [
        svg_to_pdf(&compressed).map(|_| ()),
        svg_page_size(&compressed).map(|_| ()),
    ] {
        let error = result.unwrap_err();
        assert!(error.to_string().contains("more than 32 MiB"), "{error}");
    }
    // Exactly at the cap is still read in full (then fails as XML, not as a bomb).
    let mut edge = b"<svg".to_vec();
    edge.resize(32 << 20, b' ');
    let error = svg_to_pdf(&gzip(&edge)).unwrap_err();
    assert!(!error.to_string().contains("more than"), "{error}");
}

#[test]
fn sibling_groups_do_not_share_transforms_for_gradients() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
      <linearGradient id="g" gradientUnits="userSpaceOnUse" x1="0" y1="0" x2="40" y2="0">
        <stop offset="0" stop-color="#ff0000"/><stop offset="1" stop-color="#0000ff"/>
      </linearGradient>
      <g transform="translate(10 0)"><rect width="40" height="10" fill="url(#g)"/></g>
      <g transform="translate(0 20)"><rect width="40" height="10" fill="url(#g)"/></g>
    </svg>"##;
    let pdf = svg_to_pdf(svg.as_bytes()).unwrap();
    let document = lopdf::Document::load_mem(&pdf.bytes).unwrap();
    let mut matrices: Vec<Vec<f32>> = document
        .objects
        .values()
        .filter_map(|object| object.as_dict().ok())
        .filter(|dict| dict.has_type(b"Pattern"))
        .map(|dict| {
            dict.get(b"Matrix")
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_float().unwrap())
                .collect()
        })
        .collect();
    matrices.sort_by(|a, b| a.partial_cmp(b).unwrap());
    // Pattern space → page space: the y flip and each group's own offset only.
    assert_eq!(
        matrices,
        [
            vec![1., 0., 0., -1., 0., 80.],
            vec![1., 0., 0., -1., 10., 100.]
        ]
    );
    let (_, pixel) = render(&pdf.bytes);
    // Each gradient runs red to blue across its own group's rectangle.
    assert_colour(pixel(10, 5), [250, 0, 5]);
    assert_colour(pixel(49, 5), [3, 0, 252]);
    assert_colour(pixel(0, 25), [250, 0, 5]);
    assert_colour(pixel(39, 25), [3, 0, 252]);
}

#[test]
fn images_inside_an_embedded_svg_are_refused_not_dropped() {
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(&[255, 0, 0, 255].repeat(4), 2, 2, ExtendedColorType::Rgba8)
        .unwrap();
    let outer = |inner: &str| {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">
              <image width="100" height="100" href="data:image/svg+xml;base64,{}"/></svg>"#,
            base64(inner.as_bytes())
        )
    };
    let blue = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="#0000ff"/></svg>"##;
    let pdf = svg_to_pdf(outer(blue).as_bytes()).unwrap();
    let (_, pixel) = render(&pdf.bytes);
    assert_colour(pixel(50, 50), [0, 0, 255]);

    let with_image = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><image width="10" height="10" href="data:image/png;base64,{}"/></svg>"#,
        base64(&png)
    );
    assert_eq!(
        svg_to_pdf(outer(&with_image).as_bytes()).unwrap_err(),
        SvgError::Unsupported(vec![NESTED_IMAGES.to_owned()])
    );

    let remote = r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 10 10"><image width="10" height="10" xlink:href="https://example.invalid/n.png"/><rect width="1" height="1" fill="url(https://example.invalid/p.svg#q)"/></svg>"#;
    assert_eq!(
        svg_to_pdf(outer(remote).as_bytes()).unwrap_err(),
        SvgError::ExternalResources(vec![
            "https://example.invalid/n.png".into(),
            "https://example.invalid/p.svg#q".into(),
        ])
    );
}

#[test]
fn miter_clip_and_arcs_joins_are_refused() {
    let line = |join: &str| {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><path d="M1 1 L5 9 L9 1" fill="none" stroke="black" {join}/></svg>"#
        )
    };
    for (join, listed) in [
        (r#"stroke-linejoin="miter-clip""#, "miter-clip line joins"),
        (r#"stroke-linejoin="arcs""#, "arcs line joins"),
        (r#"style="stroke-linejoin : arcs""#, "arcs line joins"),
    ] {
        assert_eq!(
            svg_to_pdf(line(join).as_bytes()).unwrap_err(),
            SvgError::Unsupported(vec![listed.to_owned()]),
            "{join}"
        );
    }
    assert!(svg_to_pdf(line(r#"stroke-linejoin="bevel""#).as_bytes()).is_ok());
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

#[test]
fn root_attribute_selectors_still_match_and_the_view_box_still_sets_the_page() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100" viewBox="0 0 100 50">
        <style>svg[width="200"] rect { fill: #0000ff }</style>
        <rect x="50" y="0" width="50" height="50"/></svg>"##;
    let pdf = svg_to_pdf(svg.as_bytes()).unwrap();
    assert_eq!(
        pdf.page,
        PageSize {
            width: 100.,
            height: 50.
        }
    );
    let (_, pixel) = render(&pdf.bytes);
    // Blue, not the default black: the root kept the width the selector tests.
    assert_colour(pixel(75, 25), [0, 0, 255]);
    assert_colour(pixel(25, 25), [255, 255, 255]);
}

#[test]
fn a_view_box_with_another_aspect_than_the_viewport_still_fills_the_page() {
    for aspect in [
        "",
        r#"preserveAspectRatio="xMinYMax slice""#,
        r#"preserveAspectRatio="none""#,
    ] {
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="200" viewBox="10 0 100 50" {aspect}>
            <rect x="60" y="0" width="50" height="50" fill="#0000ff"/></svg>"##
        );
        let pdf = svg_to_pdf(svg.as_bytes()).unwrap();
        assert_eq!(
            pdf.page,
            PageSize {
                width: 100.,
                height: 50.
            },
            "{aspect}"
        );
        let (_, pixel) = render(&pdf.bytes);
        assert_colour(pixel(75, 25), [0, 0, 255]);
        assert_colour(pixel(25, 25), [255, 255, 255]);
        assert_colour(pixel(99, 1), [0, 0, 255]);
    }
}

fn system_fonts_present() -> bool {
    let mut fonts = usvg::fontdb::Database::new();
    fonts.load_system_fonts();
    !fonts.is_empty()
}

fn nested(inner: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100">
          <image width="200" height="100" href="data:image/svg+xml;base64,{}"/></svg>"#,
        base64(inner.as_bytes())
    )
}

#[test]
fn text_inside_an_embedded_svg_gets_fonts_or_is_refused() {
    let inner = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100"><text x="10" y="80" font-size="80">Hi</text></svg>"#;
    let result = svg_to_pdf(nested(inner).as_bytes());
    if system_fonts_present() {
        // The outer file has no <text>; fonts must still be loaded for this one.
        let pdf = result.unwrap();
        let readback = assert_readable_everywhere(&pdf.bytes);
        assert!(
            readback.pdfium_ink[0] > 0 && readback.hayro_ink[0] > 0,
            "the nested text was not drawn"
        );
        let (_, pixel) = render(&pdf.bytes);
        let dark = (0..200)
            .flat_map(|x| (0..100).map(move |y| (x, y)))
            .filter(|&(x, y)| pixel(x, y).iter().all(|c| *c < 80))
            .count();
        assert!(dark > 300, "{dark} dark pixels");
    } else {
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains("text could not be rendered: no font for"),
            "{error}"
        );
    }
}

#[test]
fn text_without_a_font_for_its_characters_is_refused_outer_and_nested() {
    // U+0378 is unassigned: no font has a glyph for it.
    let text = r#"<text x="10" y="80" font-size="40">A&#x378;</text>"#;
    let outer =
        format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100">{text}</svg>"#);
    let inner =
        format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100">{text}</svg>"#);
    for svg in [outer, nested(&inner)] {
        let error = svg_to_pdf(svg.as_bytes()).unwrap_err();
        let SvgError::Unsupported(list) = &error else {
            panic!("{error:?}");
        };
        assert_eq!(list.len(), 1, "{list:?}");
        assert!(
            list[0].starts_with("text could not be rendered: no font for \""),
            "{list:?}"
        );
        assert!(list[0].contains('\u{378}'), "{list:?}");
        if system_fonts_present() {
            assert!(!list[0].contains('A'), "{list:?}");
        }
    }
}

#[test]
fn embedded_images_that_cannot_be_used_stop_the_conversion() {
    let image = |href: &str| {
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
              <rect width="10" height="10" fill="#00ff00"/>
              <image width="10" height="10" href="{href}"/></svg>"##
        )
    };
    for (href, listed) in [
        ("data:image/bmp;base64,Qk0=", UNSUPPORTED_FORMATS),
        ("data:application/pdf;base64,JVBERi0=", UNSUPPORTED_FORMATS),
        ("data:image/png;base64,***", UNREADABLE_IMAGES),
        ("data:,hello", "unreadable embedded SVG images"),
    ] {
        assert_eq!(
            svg_to_pdf(image(href).as_bytes()).unwrap_err(),
            SvgError::Unsupported(vec![listed.to_owned()]),
            "{href}"
        );
    }
    let gif = image("data:image/gif;base64,R0lGODlhAQABAAAAACw=");
    assert_eq!(
        svg_to_pdf(gif.as_bytes()).unwrap_err(),
        SvgError::Unsupported(vec!["GIF images".to_owned()])
    );
}

#[test]
fn text_dropped_for_lack_of_any_font_is_detected() {
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100">
        <defs><text id="unused">Defs</text></defs>
        <text x="1" y="1" display="none">Hidden</text>
        <text x="1" y="1">   </text>
        <text x="10" y="80">Hello <tspan>world</tspan></text></svg>"#;
    let count = count_text(&parse_xml(svg).unwrap());
    assert_eq!(count.elements, 1);
    assert_eq!(count.sample, "Hello world");
    // An empty font database makes usvg leave the text out entirely…
    let empty = Tree::from_str(svg, &usvg::Options::default()).unwrap();
    assert_eq!(text_nodes(empty.root()), 0);
    // …while the conversion's own fonts keep it (control).
    let fonts = system_fonts();
    let options = usvg::Options {
        fontdb: fonts.db,
        font_resolver: font_resolver(fonts.fallback),
        ..Default::default()
    };
    let with_fonts = Tree::from_str(svg, &options).unwrap();
    if !with_fonts.fontdb().is_empty() {
        assert_eq!(text_nodes(with_fonts.root()), 1);
    }
}

#[test]
fn a_600_to_1_viewport_scale_keeps_the_view_box_edge_on_the_page() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="60000" height="100"
        viewBox="0 0 100 100" preserveAspectRatio="none">
        <rect x="99" y="0" width="1" height="100" fill="#0000ff"/></svg>"##;
    let pdf = svg_to_pdf(svg.as_bytes()).unwrap();
    assert_eq!(
        pdf.page,
        PageSize {
            width: 100.,
            height: 100.
        }
    );
    let (_, pixel) = render(&pdf.bytes);
    assert_colour(pixel(99, 50), [0, 0, 255]);
    assert_colour(pixel(97, 50), [255, 255, 255]);
    // No operand is rounded to a few decimals.
    let document = lopdf::Document::load_mem(&pdf.bytes).unwrap();
    let page = document.get_pages()[&1];
    let content = String::from_utf8(document.get_page_content(page)).unwrap();
    assert!(content.contains("0.0016666666666666"), "{content}");
}

#[test]
fn raster_data_images_are_decoded_before_conversion() {
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 90)
        .encode(&[10, 20, 30].repeat(4), 2, 2, jpeg_encoder::ColorType::Rgb)
        .unwrap();
    let image = |href: &str| {
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
              <rect width="10" height="10" fill="#00ff00"/>
              <image width="10" height="10" href="{href}"/></svg>"##
        )
    };
    for href in [
        // The reviewer's case: a PNG MIME type over "hello".
        "data:image/png;base64,aGVsbG8=".to_owned(),
        // A JPEG labelled as PNG.
        format!("data:image/png;base64,{}", base64(&jpeg)),
        // A PNG signature with no image behind it.
        format!("data:image/png;base64,{}", base64(b"\x89PNG\r\n\x1a\n")),
    ] {
        assert_eq!(
            svg_to_pdf(image(&href).as_bytes()).unwrap_err(),
            SvgError::Unsupported(vec![UNREADABLE_IMAGES.to_owned()]),
            "{href}"
        );
    }
    // Control: the same JPEG with its own MIME type converts.
    let jpeg_href = format!("data:image/jpeg;base64,{}", base64(&jpeg));
    assert!(svg_to_pdf(image(&jpeg_href).as_bytes()).is_ok());
}

#[test]
fn text_that_cannot_be_counted_is_refused() {
    for (svg, listed) in [
        (
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><switch><text y="5">A</text><rect width="1" height="1"/></switch></svg>"#,
            "switch elements",
        ),
        (
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><defs><g id="label"><text y="5">A</text></g></defs><use href="#label"/></svg>"##,
            "text reused with use elements",
        ),
    ] {
        assert_eq!(
            svg_to_pdf(svg.as_bytes()).unwrap_err(),
            SvgError::Unsupported(vec![listed.to_owned()]),
            "{svg}"
        );
    }
    // Control: <use> of a shape is fine.
    let shape = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><defs><rect id="r" width="10" height="10"/></defs><use href="#r"/></svg>"##;
    assert!(svg_to_pdf(shape.as_bytes()).is_ok());
}

fn first_glyph_family(svg: &str, fonts: &Fonts) -> Option<String> {
    let options = usvg::Options {
        fontdb: Arc::clone(&fonts.db),
        font_resolver: font_resolver(fonts.fallback.clone()),
        ..Default::default()
    };
    let tree = Tree::from_str(svg, &options).unwrap();
    fn first_text(group: &Group) -> Option<&usvg::Text> {
        group.children().iter().find_map(|node| match node {
            Node::Text(text) => Some(&**text),
            Node::Group(group) => first_text(group),
            _ => None,
        })
    }
    let text = first_text(tree.root())?;
    let glyph = text.layouted().first()?.positioned_glyphs.first()?;
    let face = tree.fontdb().face(glyph.font)?;
    Some(face.families.first()?.0.clone())
}

#[test]
fn font_family_entries_resolve_in_css_order() {
    let mut fonts = system_fonts();
    let dejavu = fonts.db.query(&usvg::fontdb::Query {
        families: &[usvg::fontdb::Family::Name("DejaVu Sans")],
        ..Default::default()
    });
    if dejavu.is_none() {
        eprintln!("DejaVu Sans is not installed here; CSS-order check skipped");
        return;
    }
    Arc::make_mut(&mut fonts.db).set_serif_family("No Such Serif Family");
    let svg = |family: &str| {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 50"><text y="40" style='font-family: {family}'>Hi</text></svg>"#
        )
    };
    // serif is missing, so the explicitly named installed family wins.
    assert_eq!(
        first_glyph_family(&svg(r#"serif, "DejaVu Sans""#), &fonts).as_deref(),
        Some("DejaVu Sans")
    );
    // Nothing in the list is installed: the fallback still draws the text.
    let fallback = first_glyph_family(&svg("serif, \"No Such Family\""), &fonts);
    assert!(fallback.is_some());
    assert_eq!(fallback, fonts.fallback);
}

#[test]
fn an_offset_view_box_in_a_huge_viewport_is_refused_not_cropped() {
    // The reviewer's case: centred meet at scale 1 puts the drawing at
    // x ≈ 5e11 in usvg's f32 tree, where the 10-unit origin is lost and the
    // blue rectangle would fall off the page while the green one keeps ink.
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="1000000000000" height="100" viewBox="-10 0 100 100">
      <rect x="-10" width="5" height="100" fill="blue"/>
      <rect x="20" width="5" height="100" fill="green"/>
    </svg>"#;
    match svg_to_pdf(svg.as_bytes()) {
        Err(SvgError::Unsupported(list)) => {
            assert!(list.contains(&VIEWPORT_TOO_LARGE.to_owned()), "{list:?}")
        }
        Err(error) => panic!("{error:?}"),
        Ok(pdf) => {
            let (_, pixel) = render(&pdf.bytes);
            assert_colour(pixel(2, 50), [0, 0, 255]);
            assert_colour(pixel(32, 50), [0, 128, 0]);
        }
    }
}

#[test]
fn an_ordinary_offset_view_box_lands_both_colours_on_the_page() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100" viewBox="10 10 100 50">
      <rect x="10" y="10" width="10" height="50" fill="blue"/>
      <rect x="100" y="10" width="10" height="50" fill="#00ff00"/>
    </svg>"##;
    let pdf = svg_to_pdf(svg.as_bytes()).unwrap();
    assert_eq!(
        pdf.page,
        PageSize {
            width: 100.,
            height: 50.
        }
    );
    let (_, pixel) = render(&pdf.bytes);
    assert_colour(pixel(5, 25), [0, 0, 255]);
    assert_colour(pixel(95, 25), [0, 255, 0]);
    assert_colour(pixel(50, 25), [255, 255, 255]);
}

#[test]
fn view_boxes_f32_cannot_carry_are_refused_with_the_reason() {
    for (svg, reason) in [
        (
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1" viewBox="0 0 10000 10000"><rect width="5000" height="5000"/></svg>"#,
            SCALE_TOO_EXTREME,
        ),
        (
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="20000000 0 100 100"><rect width="5" height="5"/></svg>"#,
            VIEW_BOX_TOO_LARGE,
        ),
        (
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="200000 0 10 10"><rect x="200000" width="5" height="5"/></svg>"#,
            ORIGIN_TOO_FAR,
        ),
        // A nested <svg> maps its viewBox with usvg's f32 transforms too.
        (
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><svg width="100" height="100" viewBox="0 0 1000000 1000000"><rect width="500000" height="500000"/></svg></svg>"#,
            SCALE_TOO_EXTREME,
        ),
    ] {
        let SvgError::Unsupported(list) = svg_to_pdf(svg.as_bytes()).unwrap_err() else {
            panic!("{svg}");
        };
        assert!(list.contains(&reason.to_owned()), "{svg}: {list:?}");
    }
}

#[test]
fn use_is_checked_under_both_href_spellings() {
    // usvg follows xlink:href first; here it points at text while href
    // points at a shape.
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 10 10">
      <defs><rect id="shape" width="5" height="5"/><g id="label"><text y="5">A</text></g></defs>
      <use href="#shape" xlink:href="#label"/></svg>"##;
    assert_eq!(
        svg_to_pdf(svg.as_bytes()).unwrap_err(),
        SvgError::Unsupported(vec!["text reused with use elements".to_owned()])
    );
}

/// Refused, or converted so that blue and green both show where expected.
#[track_caller]
fn refused_or_faithful(svg: &str, blue: (u32, u32), green: (u32, u32)) {
    match svg_to_pdf(svg.as_bytes()) {
        Err(SvgError::Unsupported(_) | SvgError::RenderMismatch(_)) => {}
        Err(error) => panic!("{error:?}"),
        Ok(pdf) => {
            let (_, pixel) = render(&pdf.bytes);
            assert_colour(pixel(blue.0, blue.1), [0, 0, 255]);
            assert_colour(pixel(green.0, green.1), [0, 128, 0]);
        }
    }
}

#[test]
fn a_nested_svg_far_away_keeps_or_refuses_its_offset_view_box() {
    // The reviewer's r5 case (a): usvg composes x with the viewBox origin in
    // f32 and loses the 10 units; the blue rectangle would leave the page.
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
      <g transform="translate(-268435456 0)">
        <svg x="268435456" width="100" height="100" viewBox="-10 0 100 100" overflow="visible">
          <rect x="-10" width="5" height="100" fill="blue"/>
          <rect x="20" width="5" height="100" fill="green"/>
        </svg>
      </g>
    </svg>"#;
    refused_or_faithful(svg, (2, 50), (32, 50));
    let SvgError::Unsupported(list) = svg_to_pdf(svg.as_bytes()).unwrap_err() else {
        panic!("expected a listed refusal");
    };
    assert_eq!(list, [COORDINATES_TOO_LARGE]);
}

#[test]
fn a_far_transparency_group_keeps_or_refuses_its_strip() {
    // The reviewer's r5 case (b): the form BBox rounded to f32 clipped the
    // 3 pt blue strip at 96..99.
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="99" height="100" viewBox="0 0 99 100">
      <rect width="5" height="100" fill="green"/>
      <g transform="translate(100000000 0)" opacity="0.5">
        <rect x="-99999904" width="8" height="100" fill="blue"/>
      </g>
    </svg>"#;
    match svg_to_pdf(svg.as_bytes()) {
        Err(SvgError::Unsupported(_) | SvgError::RenderMismatch(_)) => {}
        Err(error) => panic!("{error:?}"),
        Ok(pdf) => {
            let (_, pixel) = render(&pdf.bytes);
            assert_colour(pixel(97, 50), [127, 127, 255]);
        }
    }
    // The same group near the origin converts, strip included.
    let near = r#"<svg xmlns="http://www.w3.org/2000/svg" width="99" height="100" viewBox="0 0 99 100">
      <rect width="5" height="100" fill="green"/>
      <g transform="translate(90000 0)" opacity="0.5">
        <rect x="-89904" width="8" height="100" fill="blue"/>
      </g>
    </svg>"#;
    let pdf = svg_to_pdf(near.as_bytes()).unwrap();
    let (_, pixel) = render(&pdf.bytes);
    assert_colour(pixel(97, 50), [127, 127, 255]);
    assert_colour(pixel(2, 50), [0, 128, 0]);
}

#[test]
fn a_path_missing_from_the_pdf_is_caught_before_publication() {
    // Control: the drawing passes the comparison. Path 1 is the circle
    // (missing from the PDF); path 3 the white stroke, whose absence shows
    // green where the SVG is white (extra ink in the PDF).
    svg_to_pdf(DRAWING.as_bytes()).unwrap();
    for (index, what) in [(1, "missing"), (3, "extra")] {
        DROP_PATH.with(|drop| drop.set(Some(index)));
        let result = svg_to_pdf(DRAWING.as_bytes());
        DROP_PATH.with(|drop| drop.set(None));
        let Err(SvgError::RenderMismatch(detail)) = result else {
            panic!("path {index}: {result:?}");
        };
        assert!(detail.contains(what), "{detail}");
        let message = SvgError::RenderMismatch(detail).to_string();
        assert!(
            message.starts_with("The PDF does not match the SVG rendering ("),
            "{message}"
        );
    }
}

#[test]
fn the_comparison_flags_ink_on_either_side() {
    const SIDE: usize = 20;
    let white = vec![[255u8; 3]; SIDE * SIDE];
    let mut square = white.clone();
    for y in 5..15 {
        for x in 5..15 {
            square[y * SIDE + x] = [0, 0, 0];
        }
    }
    // Missing from the other render: the flat centre of the square counts
    // (its outer rows are anti-aliasing margin).
    let (missing, near) = disagreement(&square, &white, SIDE, SIDE);
    assert_eq!(missing, 16);
    assert_eq!(near, (8, 8));
    // Swapped: the square is extra ink compared with a blank reference,
    // which has no ink to compare, so only the square side reports it.
    assert_eq!(disagreement(&white, &square, SIDE, SIDE).0, 0);
    // Identical renders never disagree.
    assert_eq!(disagreement(&square, &square, SIDE, SIDE).0, 0);
}

#[test]
#[ignore = "timing; run with --release --ignored --nocapture"]
fn comparison_time_on_the_scenario_drawing() {
    let svg = include_str!("../../../../acceptance/pdf-tool-svg-to-pdf.yaml");
    let start = svg.find("<svg").unwrap();
    let end = svg.find("</svg>").unwrap() + "</svg>".len();
    let drawing: String = svg[start..end]
        .lines()
        .map(str::trim)
        .collect::<Vec<_>>()
        .join("\n");
    svg_to_pdf(drawing.as_bytes()).unwrap();
    let time = |skip: bool| {
        SKIP_COMPARISON.with(|flag| flag.set(skip));
        let started = std::time::Instant::now();
        for _ in 0..20 {
            svg_to_pdf(drawing.as_bytes()).unwrap();
        }
        SKIP_COMPARISON.with(|flag| flag.set(false));
        started.elapsed() / 20
    };
    let without = time(true);
    let with = time(false);
    eprintln!(
        "svg_to_pdf on the scenario drawing: {without:?} without, {with:?} with the comparison"
    );
}
