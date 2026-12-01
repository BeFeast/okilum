//! Structure fixtures: outlines, AcroForm, annotations, mixed sizes,
//! rotation, and a (structurally) signed file.

use super::writer::{label, text_string, Writer, HELVETICA};

/// Pages of [`structure`]: (MediaBox width, height, `/Rotate`).
pub const STRUCTURE_PAGES: &[(f32, f32, i32)] = &[
    (612., 792., 0),
    (595., 842., 0),
    (300., 200., 90),
    (612., 792., 270),
];

/// Four pages ([`STRUCTURE_PAGES`]) with a "Page N" label each, plus:
///
/// - `/Outlines` with two entries: `Introduction` → page 1 and the Cyrillic
///   `Глава 2` → page 3;
/// - an `/AcroForm` with one text field `title` (value `Structure`) on page 1;
/// - on page 1, a URI link to `https://example.org/`, a GoTo link to page 2
///   and a `/Text` note annotation.
pub fn structure() -> Vec<u8> {
    let mut w = Writer::new();
    let catalog = w.reserve();
    let pages = w.reserve();
    let page_ids: Vec<usize> = STRUCTURE_PAGES.iter().map(|_| w.reserve()).collect();
    let helv = w.add(HELVETICA);

    let field = w.add(format!(
        "<< /Type /Annot /Subtype /Widget /F 4 /P {} 0 R /Rect [72 600 300 620] \
         /FT /Tx /T (title) /V (Structure) /DA (/Helv 10 Tf 0 g) >>",
        page_ids[0]
    ));
    let uri = w.add(
        "<< /Type /Annot /Subtype /Link /Rect [72 500 300 520] /Border [0 0 0] \
         /A << /S /URI /URI (https://example.org/) >> >>",
    );
    let goto = w.add(format!(
        "<< /Type /Annot /Subtype /Link /Rect [72 460 300 480] /Border [0 0 0] \
         /Dest [{} 0 R /Fit] >>",
        page_ids[1]
    ));
    let note =
        w.add("<< /Type /Annot /Subtype /Text /Rect [400 700 420 720] /Contents (Fixture note) >>");

    for (index, (&(width, height, rotate), &id)) in
        STRUCTURE_PAGES.iter().zip(&page_ids).enumerate()
    {
        let mut text = label("F1", 24., 36., 36., &format!("Page {}", index + 1));
        if index == 0 {
            text.push_str(&label("F1", 12., 72., 505., "Link to example.org"));
            text.push_str(&label("F1", 12., 72., 465., "Link to page 2"));
        }
        let content = w.stream("", text.as_bytes());
        let annots = if index == 0 {
            format!("/Annots [{field} 0 R {uri} 0 R {goto} 0 R {note} 0 R]")
        } else {
            String::new()
        };
        w.set(
            id,
            format!(
                "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 {width} {height}] /Rotate {rotate} \
                 /Resources << /Font << /F1 {helv} 0 R /Helv {helv} 0 R >> >> \
                 /Contents {content} 0 R {annots} >>"
            ),
        );
    }
    let kids: Vec<String> = page_ids.iter().map(|id| format!("{id} 0 R")).collect();
    w.set(
        pages,
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            kids.len()
        ),
    );

    let outlines = w.reserve();
    let first = w.reserve();
    let second = w.reserve();
    w.set(
        first,
        format!(
            "<< /Title {} /Parent {outlines} 0 R /Next {second} 0 R /Dest [{} 0 R /Fit] >>",
            text_string("Introduction"),
            page_ids[0]
        ),
    );
    w.set(
        second,
        format!(
            "<< /Title {} /Parent {outlines} 0 R /Prev {first} 0 R /Dest [{} 0 R /Fit] >>",
            text_string("Глава 2"),
            page_ids[2]
        ),
    );
    w.set(
        outlines,
        format!("<< /Type /Outlines /First {first} 0 R /Last {second} 0 R /Count 2 >>"),
    );
    let acroform = w.add(format!(
        "<< /Fields [{field} 0 R] /DA (/Helv 10 Tf 0 g) /DR << /Font << /Helv {helv} 0 R >> >> >>"
    ));
    w.set(
        catalog,
        format!(
            "<< /Type /Catalog /Pages {pages} 0 R /Outlines {outlines} 0 R /PageMode /UseOutlines \
             /AcroForm {acroform} 0 R >>"
        ),
    );
    w.finish(catalog)
}

const BYTE_RANGE_PLACEHOLDER: &str = "[0 0000000000 0000000000 0000000000]";
const SIGNATURE_HEX_LEN: usize = 2 * 1024;

/// One page carrying a signature field `Signature1` whose `/V` is a
/// `/Type /Sig` dictionary (`adbe.pkcs7.detached`) with a correct
/// `/ByteRange` over the whole file.
///
/// `/Contents` is zero-filled, not a CMS blob: the file is "already signed"
/// for detection and preservation tests, never valid for validation.
pub fn signed() -> Vec<u8> {
    let mut w = Writer::new();
    let catalog = w.reserve();
    let pages = w.reserve();
    let page = w.reserve();
    let helv = w.add(HELVETICA);
    let signature = w.add(format!(
        "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached \
         /M (D:20261201000000Z) /ByteRange {BYTE_RANGE_PLACEHOLDER} /Contents <{}> >>",
        "0".repeat(SIGNATURE_HEX_LEN)
    ));
    let field = w.add(format!(
        "<< /Type /Annot /Subtype /Widget /F 132 /P {page} 0 R /Rect [0 0 0 0] \
         /FT /Sig /T (Signature1) /V {signature} 0 R >>"
    ));
    let content = w.stream("", label("F1", 24., 36., 36., "Signed page").as_bytes());
    w.set(
        page,
        format!(
            "<< /Type /Page /Parent {pages} 0 R /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 {helv} 0 R >> >> /Contents {content} 0 R \
             /Annots [{field} 0 R] >>"
        ),
    );
    w.set(
        pages,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>"),
    );
    let acroform = w.add(format!("<< /Fields [{field} 0 R] /SigFlags 3 >>"));
    w.set(
        catalog,
        format!("<< /Type /Catalog /Pages {pages} 0 R /AcroForm {acroform} 0 R >>"),
    );
    let mut out = w.finish(catalog);

    let find = |haystack: &[u8], needle: &[u8]| {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
            .expect("signature placeholder present")
    };
    let contents_start = find(&out, b"/Contents <0") + b"/Contents ".len();
    let contents_end = contents_start + SIGNATURE_HEX_LEN + 2;
    let byte_range = format!(
        "[0 {contents_start:010} {contents_end:010} {:010}]",
        out.len() - contents_end
    );
    assert_eq!(byte_range.len(), BYTE_RANGE_PLACEHOLDER.len());
    let at = find(&out, BYTE_RANGE_PLACEHOLDER.as_bytes());
    out[at..at + byte_range.len()].copy_from_slice(byte_range.as_bytes());
    out
}
