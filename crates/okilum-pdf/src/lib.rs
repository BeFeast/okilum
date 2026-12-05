//! Synchronous, GPUI-free PDF core over one process-wide PDFium engine thread.
//!
//! Native PDFium handles never leave the engine thread. Callers interact
//! through [`PdfDocument`] or queue synchronous work via [`with_engine`].

mod catalog;
pub mod clipboard;
pub mod doc;
pub mod engine;
#[cfg(any(test, feature = "test-support"))]
pub mod fixture;
pub mod forms;
pub mod images;
pub mod ops;
pub mod outline;
pub mod output;
pub mod pages;
pub mod render;
pub mod replace;
mod save;
pub mod security;
pub mod signatures;
pub mod text;

#[cfg(test)]
mod form_tests;
#[cfg(test)]
mod image_tests;
#[cfg(test)]
mod matrix_tests;
#[cfg(test)]
mod page_tests;
#[cfg(test)]
mod spikes;
#[cfg(test)]
mod tests;

pub use clipboard::{clipboard_image, copy_image, CopyError};
pub use doc::{has_signatures, EncryptionInfo, OpenError, PdfDocument, Permissions};
pub use engine::{
    configure_library_location, library_location, with_engine, Engine, LibraryLocation,
};
pub use forms::{
    fill_form, fill_form_to_file, fill_form_to_file_with_cancel, flatten_form,
    flatten_form_to_file, list_form_fields, FormError, FormField, FormFieldKind, FormFillOptions,
    FormValue, FormWriteError, UnsupportedFormFeature,
};
pub use image;
pub use images::{
    ExtractError, ExtractedImage, ExtractedImages, ImageFormat, ImageSink, SkipReason,
    SkippedImage, MAX_IMAGE_PIXELS,
};
pub use outline::{OutlineEntry, MAX_OUTLINE_DEPTH, MAX_OUTLINE_ENTRIES};
pub use output::{
    write_output, BoundSource, FileIdentity, ImageFolderSink, OutputCheck, OutputError,
    OutputTarget, PublishedOutput, VerifiedPdf,
};
pub use pages::{
    delete, extract, merge, reorder, rotate, split, verify_pages, Dropped, ExpectedPage, OpControl,
    PageOpError, PageOpOutput, Progress, Rotation, Split, IMPORT_CHUNK_PAGES,
};
pub use pdfium_render;
pub use render::{bitmap_size, Bitmap, PageSize, MAX_SIDE};
pub use replace::{prepare_replace, PageEdit, ReplaceError, ReplacePlan, ReplaceRefusal};
pub use secrecy::SecretString;
pub use signatures::{scan_signatures, SignatureFindings, SignatureScan};
pub use text::{Glyph, SearchHit, TextBox};

/// Whether this crate was built with its `test-support` feature.
pub const TEST_SUPPORT: bool = cfg!(feature = "test-support");
