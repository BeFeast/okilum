//! `FPDF_SaveAsCopy` into memory, on the engine thread.

use pdfium_render::prelude::{PdfiumLibraryBindings, FPDF_DOCUMENT, FPDF_FILEWRITE};
use std::ffi::{c_int, c_ulong, c_void};

/// `FPDF_NO_INCREMENTAL` from `fpdf_save.h` (2 in every binding up to
/// pdfium_8125). pdfium-render keeps its bindgen module private, so the value
/// is mirrored here.
pub(crate) const FPDF_NO_INCREMENTAL: u32 = 2;

#[repr(C)]
struct Sink {
    base: FPDF_FILEWRITE,
    bytes: Vec<u8>,
}

unsafe extern "C" fn write_block(
    this: *mut FPDF_FILEWRITE,
    data: *const c_void,
    size: c_ulong,
) -> c_int {
    // SAFETY: `this` is the first field of a live `Sink` (repr(C)) passed to FPDF_SaveAsCopy.
    let sink = unsafe { &mut *this.cast::<Sink>() };
    if size > 0 {
        let data = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size as usize) };
        sink.bytes.extend_from_slice(data);
    }
    1
}

/// `FPDF_SaveAsCopy(document, flags)` collected in memory; `None` when PDFium fails.
pub(crate) fn save_as_copy(
    api: &dyn PdfiumLibraryBindings,
    handle: FPDF_DOCUMENT,
    flags: u32,
) -> Option<Vec<u8>> {
    let mut sink = Sink {
        base: FPDF_FILEWRITE {
            version: 1,
            WriteBlock: Some(write_block),
        },
        bytes: Vec::new(),
    };
    let ok = unsafe { api.FPDF_SaveAsCopy(handle, &mut sink.base, flags as _) };
    (ok != 0).then_some(sink.bytes)
}
