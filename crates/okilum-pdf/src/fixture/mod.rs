//! Writes small, valid PDFs for tests, so no large binary is committed.
//!
//! With the `fixture-matrix` feature (always on in this crate's own tests) it
//! also generates the form, image and structure fixtures of the PDF tool
//! design (section 4.2) and the independent-reader check
//! [`assert_readable_everywhere`].

#[cfg(any(test, feature = "fixture-matrix"))]
mod forms;
#[cfg(any(test, feature = "fixture-matrix"))]
mod images;
#[cfg(any(test, feature = "fixture-matrix"))]
mod readers;
#[cfg(any(test, feature = "fixture-matrix"))]
mod structure;
#[cfg(any(test, feature = "fixture-matrix"))]
mod writer;

#[cfg(any(test, feature = "fixture-matrix"))]
pub use forms::{forms, FieldKind, FORM_FIELDS};
#[cfg(any(test, feature = "fixture-matrix"))]
pub use images::{images, IMAGE_FIXTURE};
#[cfg(any(test, feature = "fixture-matrix"))]
pub use readers::{
    assert_readable_everywhere, hayro_render, readable_everywhere,
    readable_everywhere_with_blank_pages, Readback, RgbaBitmap,
};
#[cfg(any(test, feature = "fixture-matrix"))]
pub use structure::{signed, structure, STRUCTURE_PAGES};
#[cfg(any(test, feature = "fixture-matrix"))]
pub use writer::{text_string, zlib_stored, Writer};

/// One page per entry: (width, height, fill RGB). Each page is filled
/// with its colour and carries a line of Helvetica text, with the standard PDF font.
pub fn pdf(pages: &[(f32, f32, [f32; 3])]) -> Vec<u8> {
    let mut objects: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        String::new(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ];
    let mut kids = Vec::new();
    for (index, (width, height, [r, g, b])) in pages.iter().enumerate() {
        let page_id = objects.len() + 1;
        let content_id = page_id + 1;
        kids.push(format!("{page_id} 0 R"));
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] \
             /Resources << /Font << /F1 3 0 R >> >> /Contents {content_id} 0 R >>"
        ));
        let stream = format!(
            "{r} {g} {b} rg 0 0 {width} {height} re f \
             BT /F1 24 Tf 0 0 0 rg 36 36 Td (Page {}) Tj ET",
            index + 1
        );
        objects.push(format!(
            "<< /Length {} >>\nstream\n{stream}\nendstream",
            stream.len()
        ));
    }
    objects[1] = format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        pages.len()
    );
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", index + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}
