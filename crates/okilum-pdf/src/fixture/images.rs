//! Image fixture: the image encodings of the design's section 4.2 on one page.

use super::writer::{label, zlib_stored, Writer, HELVETICA};

/// What [`images`] places on its page, in drawing order.
///
/// Each entry is (resource or kind, PDF rectangle `[x0 y0 x1 y1]`). `ImDct`
/// is drawn twice from the same XObject. JPX (JPEG 2000) is not generated:
/// there is no encoder in the dependency tree; the vault PDFs on the pool
/// host cover it.
pub const IMAGE_FIXTURE: &[(&str, [f32; 4])] = &[
    ("ImDct", [72., 600., 144., 672.]),
    ("ImCmyk", [180., 600., 252., 672.]),
    ("ImFlate", [288., 600., 360., 672.]),
    ("ImBit", [396., 600., 468., 672.]),
    ("ImAlpha", [72., 480., 144., 552.]),
    ("inline", [180., 480., 252., 552.]),
    ("FxImage", [288., 480., 360., 552.]),
    ("ImDct", [396., 480., 468., 552.]),
];

const SIDE: u32 = 32;

fn jpeg(pixels: &[u8], color: jpeg_encoder::ColorType) -> Vec<u8> {
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, 90)
        .encode(pixels, SIDE as u16, SIDE as u16, color)
        .expect("in-memory JPEG encoding");
    out
}

fn rgb(f: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
    (0..SIDE)
        .flat_map(|y| (0..SIDE).map(move |x| (x, y)))
        .flat_map(|(x, y)| f(x, y))
        .collect()
}

/// One Letter page with eight image placements:
///
/// - `ImDct`: baseline RGB JPEG (`/DCTDecode`, red→yellow ramp), used twice;
/// - `ImCmyk`: Adobe CMYK JPEG, solid cyan, `/Decode [1 0 1 0 1 0 1 0]`
///   because the encoder stores inverted (Adobe) CMYK;
/// - `ImFlate`: RGB, `/FlateDecode`, solid blue;
/// - `ImBit`: 1-bit `/DeviceGray` checkerboard, no filter;
/// - `ImAlpha`: RGB green with an 8-bit `/SMask` alpha ramp;
/// - an inline image (`BI … ID … EI`, `/AHx`), solid magenta;
/// - `Fx`: a Form XObject that draws its own image `ImInner` (solid orange).
pub fn images() -> Vec<u8> {
    let mut w = Writer::new();
    let catalog = w.reserve();
    let pages = w.reserve();
    let page = w.reserve();
    let helv = w.add(HELVETICA);
    let image = |bpc: u8, space: &str, extra: &str| {
        format!(
            "/Type /XObject /Subtype /Image /Width {SIDE} /Height {SIDE} \
             /ColorSpace {space} /BitsPerComponent {bpc} {extra}"
        )
    };

    let dct_pixels = rgb(|x, _| [255, (x * 8) as u8, 0]);
    let dct = w.stream(
        &image(8, "/DeviceRGB", "/Filter /DCTDecode"),
        &jpeg(&dct_pixels, jpeg_encoder::ColorType::Rgb),
    );
    let cmyk_pixels: Vec<u8> = (0..SIDE * SIDE).flat_map(|_| [255, 0, 0, 0]).collect();
    let cmyk = w.stream(
        &image(
            8,
            "/DeviceCMYK",
            "/Filter /DCTDecode /Decode [1 0 1 0 1 0 1 0]",
        ),
        &jpeg(&cmyk_pixels, jpeg_encoder::ColorType::Cmyk),
    );
    let flate = w.stream(
        &image(8, "/DeviceRGB", "/Filter /FlateDecode"),
        &zlib_stored(&rgb(|_, _| [0, 0, 255])),
    );
    let bits: Vec<u8> = (0..SIDE)
        .flat_map(|y| {
            let row = if (y / 4) % 2 == 0 { 0x0F } else { 0xF0 };
            [row; (SIDE / 8) as usize]
        })
        .collect();
    let bit = w.stream(&image(1, "/DeviceGray", ""), &bits);
    let alpha: Vec<u8> = (0..SIDE)
        .flat_map(|_| (0..SIDE).map(|x| (64 + x * 6) as u8))
        .collect();
    let smask = w.stream(
        &image(8, "/DeviceGray", "/Filter /FlateDecode"),
        &zlib_stored(&alpha),
    );
    let with_alpha = w.stream(
        &image(
            8,
            "/DeviceRGB",
            &format!("/Filter /FlateDecode /SMask {smask} 0 R"),
        ),
        &zlib_stored(&rgb(|_, _| [0, 160, 0])),
    );
    let inner = w.stream(
        &image(8, "/DeviceRGB", "/Filter /FlateDecode"),
        &zlib_stored(&rgb(|_, _| [255, 128, 0])),
    );
    let form = w.stream(
        &format!(
            "/Type /XObject /Subtype /Form /BBox [0 0 1 1] \
             /Resources << /XObject << /ImInner {inner} 0 R >> >>"
        ),
        b"/ImInner Do",
    );

    let inline_hex: String = (0..8 * 8).map(|_| "FF00FF").collect();
    let mut content = label("F1", 18., 72., 720., "Okilum image fixture");
    for (name, [x0, y0, x1, y1]) in IMAGE_FIXTURE {
        let place = format!("q {} 0 0 {} {x0} {y0} cm ", x1 - x0, y1 - y0);
        content.push_str(&place);
        match *name {
            "inline" => content.push_str(&format!(
                "BI /W 8 /H 8 /CS /RGB /BPC 8 /F /AHx ID\n{inline_hex}>\nEI Q\n"
            )),
            "FxImage" => content.push_str("/Fx Do Q\n"),
            name => content.push_str(&format!("/{name} Do Q\n")),
        }
    }
    let content = w.stream("", content.as_bytes());
    w.set(
        page,
        format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 {helv} 0 R >> /XObject << /ImDct {dct} 0 R \
             /ImCmyk {cmyk} 0 R /ImFlate {flate} 0 R /ImBit {bit} 0 R /ImAlpha {with_alpha} 0 R \
             /Fx {form} 0 R >> >> /Contents {content} 0 R >>"
        ),
    );
    w.set(
        pages,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"),
    );
    w.set(catalog, format!("<< /Type /Catalog /Pages {pages} 0 R >>"));
    w.finish(catalog)
}
