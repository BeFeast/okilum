//! Re-exports the GPUI-free `okilum-pdf` core configured for the Okilum app (#3370).

pub mod reader_output;

pub use okilum_pdf::{
    bitmap_size, configure_library_location, copy_image, library_location, pages, pdfium_render,
    security, with_engine, Bitmap, EncryptionInfo, Engine, ExtractError, ExtractedImages, Glyph,
    ImageFolderSink, LibraryLocation, OpenError, OutlineEntry, OutputTarget, PageSize, PdfDocument,
    Permissions, SearchHit, SecretString, TextBox, MAX_SIDE,
};

#[cfg(any(test, feature = "test-support"))]
pub use okilum_pdf::fixture;

/// Bundled PDFium search location for the Okilum desktop app (`../lib/okilum` on Linux).
pub const LIBRARY_LOCATION: LibraryLocation = LibraryLocation::new("okilum");

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn re_exports_core_engine_and_renders_fixture() {
        let bytes = fixture::pdf(&[(200., 100., [0., 0., 1.])]);
        let doc = PdfDocument::open(bytes, None).unwrap();
        let id = doc.id();
        assert!(with_engine(|engine| engine.contains_document(id)).unwrap());
        let bitmap = doc.render(0, 100).unwrap();
        assert_eq!((bitmap.width, bitmap.height), (100, 50));
        assert_eq!(&bitmap.bgra[..4], &[255, 0, 0, 255]);
    }
}
