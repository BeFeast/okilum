//! Thread-safe document handle backed by the process-wide PDFium registry.

use crate::engine::{close_later, with_engine};
use crate::render::PageSize;
use pdfium_render::prelude::{PdfiumLibraryBindings, FPDF_DOCUMENT};
use secrecy::{ExposeSecret, SecretString};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenError {
    NeedsPassword,
    WrongPassword,
    Unreadable,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Permissions {
    pub print: bool,
    pub copy: bool,
    pub modify: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncryptionInfo {
    pub revision: i32,
    /// Effective permissions, including those granted by explicit owner authentication.
    pub permissions: Permissions,
}

pub struct PdfDocument {
    pub(crate) id: u64,
    pub(crate) sizes: Vec<PageSize>,
    pub(crate) encryption: Option<EncryptionInfo>,
}

impl PdfDocument {
    /// Call from a background worker. Only immutable metadata crosses threads.
    pub fn open(bytes: Vec<u8>, password: Option<&SecretString>) -> Result<Self, OpenError> {
        let (id, sizes, encryption) = with_engine(|engine| engine.open_document(bytes, password))??;
        Ok(Self {
            id,
            sizes,
            encryption,
        })
    }

    /// Registry identifier of this document on the engine thread.
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn sizes(&self) -> &[PageSize] {
        &self.sizes
    }

    pub fn encryption(&self) -> Option<EncryptionInfo> {
        self.encryption
    }
}

impl PdfDocument {
    /// A new, empty document on the engine thread, closed when dropped.
    pub(crate) fn create_empty() -> Option<Self> {
        let id = with_engine(|engine| engine.create_document()).ok()??;
        Some(Self {
            id,
            sizes: Vec::new(),
            encryption: None,
        })
    }
}

impl Drop for PdfDocument {
    fn drop(&mut self) {
        close_later(self.id);
    }
}

/// Detect whether `bytes` contains digital signatures using both PDFium's
/// signature enumeration and a structural `lopdf` scan.
///
/// Checks:
/// - `FPDF_GetSignatureCount(handle) > 0`
/// - Catalog `/Perms` dictionary (e.g. `/DocMDP`, `/UR`, `/UR3` certification
///   or usage-rights signatures)
/// - Any dictionary with `/Type /Sig` or `/Type /DocTimeStamp`, or a signature
///   value dictionary carrying both `/ByteRange` and `/Contents`.
///
/// Shared core signal for S3 (page operations), S3b (in-place replace),
/// S5 (form filling/flattening), and S8 (pre-flight warning before
/// non-incremental operations).
pub fn has_signatures(bytes: &[u8], password: Option<&SecretString>) -> Result<bool, OpenError> {
    with_engine(|engine| {
        struct CloseGuard<'a> {
            handle: FPDF_DOCUMENT,
            api: &'a dyn PdfiumLibraryBindings,
        }
        impl Drop for CloseGuard<'_> {
            fn drop(&mut self) {
                unsafe { self.api.FPDF_CloseDocument(self.handle) };
            }
        }
        let (handle, _) = engine.load_raw_document(bytes, password)?;
        let guard = CloseGuard {
            handle,
            api: engine.bindings(),
        };
        Ok(raw_doc_has_signatures(
            guard.api,
            guard.handle,
            bytes,
            password,
        ))
    })?
}

/// Shared signature check when a live `FPDF_DOCUMENT` handle is already open on
/// the engine thread.
pub(crate) fn raw_doc_has_signatures(
    api: &dyn PdfiumLibraryBindings,
    handle: FPDF_DOCUMENT,
    bytes: &[u8],
    password: Option<&SecretString>,
) -> bool {
    if unsafe { api.FPDF_GetSignatureCount(handle) } > 0 {
        return true;
    }
    lopdf_has_signatures(bytes, password)
}

fn lopdf_has_signatures(bytes: &[u8], password: Option<&SecretString>) -> bool {
    let loaded = match password {
        Some(pw) => lopdf::Document::load_mem_with_options(
            bytes,
            lopdf::LoadOptions::with_password(pw.expose_secret()),
        )
        .or_else(|_| lopdf::Document::load_mem(bytes)),
        None => lopdf::Document::load_mem(bytes),
    };
    let Ok(doc) = loaded else {
        return false;
    };
    if let Ok(catalog) = doc.catalog() {
        if let Ok(perms_obj) = catalog.get(b"Perms") {
            if let Ok((_, resolved)) = doc.dereference(perms_obj) {
                if resolved.as_dict().is_ok_and(|dict| !dict.is_empty()) {
                    return true;
                }
            }
        }
    }
    doc.objects.values().any(|obj| {
        let Ok(dict) = obj.as_dict() else {
            return false;
        };
        if let Ok(ty) = dict.get(b"Type").and_then(lopdf::Object::as_name) {
            if ty == b"Sig" || ty == b"DocTimeStamp" {
                return true;
            }
        }
        dict.get(b"ByteRange")
            .and_then(|o| doc.dereference(o).map(|(_, r)| r))
            .and_then(lopdf::Object::as_array)
            .is_ok()
            && dict
                .get(b"Contents")
                .and_then(|o| doc.dereference(o).map(|(_, r)| r))
                .is_ok_and(|o| matches!(o, lopdf::Object::String(..)))
    })
}
