//! `FPDF_SaveAsCopy` into memory, on the engine thread.

use pdfium_render::prelude::{PdfiumLibraryBindings, FPDF_DOCUMENT, FPDF_FILEWRITE};
use std::ffi::{c_int, c_ulong, c_void};

/// `FPDF_INCREMENTAL` from `fpdf_save.h` (1 in every binding up to
/// pdfium_8125). Preserves original bytes as a prefix and appends an
/// incremental update section.
pub(crate) const FPDF_INCREMENTAL: u32 = 1;

/// `FPDF_NO_INCREMENTAL` from `fpdf_save.h` (2 in every binding up to
/// pdfium_8125). pdfium-render keeps its bindgen module private, so the value
/// is mirrored here.
pub(crate) const FPDF_NO_INCREMENTAL: u32 = 2;

#[repr(C)]
struct Sink<'a> {
    base: FPDF_FILEWRITE,
    write: &'a mut dyn FnMut(&[u8]),
}

unsafe extern "C" fn write_block(
    this: *mut FPDF_FILEWRITE,
    data: *const c_void,
    size: c_ulong,
) -> c_int {
    // SAFETY: `this` is the first field of a live `Sink` (repr(C)) passed to FPDF_SaveAsCopy.
    let sink = unsafe { &mut *this.cast::<Sink<'_>>() };
    if size > 0 {
        let data = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size as usize) };
        (sink.write)(data);
    }
    1
}

/// `FPDF_SaveAsCopy(document, flags)`, handing each written block to `write`
/// as PDFium produces it; `false` when PDFium fails.
pub(crate) fn save_with(
    api: &dyn PdfiumLibraryBindings,
    handle: FPDF_DOCUMENT,
    flags: u32,
    write: &mut dyn FnMut(&[u8]),
) -> bool {
    let mut sink = Sink {
        base: FPDF_FILEWRITE {
            version: 1,
            WriteBlock: Some(write_block),
        },
        write,
    };
    unsafe { api.FPDF_SaveAsCopy(handle, &mut sink.base, flags as _) != 0 }
}

/// `FPDF_SaveAsCopy(document, flags)` collected in memory; `None` when PDFium fails.
pub(crate) fn save_as_copy(
    api: &dyn PdfiumLibraryBindings,
    handle: FPDF_DOCUMENT,
    flags: u32,
) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    save_with(api, handle, flags, &mut |data| {
        bytes.extend_from_slice(data)
    })
    .then_some(bytes)
}
