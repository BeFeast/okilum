//! Thread-safe document handle backed by the process-wide PDFium registry.

use crate::engine::{close_later, with_engine};
use crate::render::PageSize;
use crate::signatures::{signature_status, SignatureStatus};
use secrecy::SecretString;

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

/// Detect digital signatures and catalog permissions in the PDF structure.
/// An empty signature field is unsigned. Returns an error if the PDF cannot
/// be opened or its signature status cannot be determined.
pub fn has_signatures(bytes: &[u8], password: Option<&SecretString>) -> Result<bool, OpenError> {
    with_engine(|engine| {
        let (handle, _) = engine.load_raw_document(bytes, password)?;
        unsafe { engine.bindings().FPDF_CloseDocument(handle) };
        Ok::<(), OpenError>(())
    })??;
    Ok(signature_status(bytes, password)? != SignatureStatus::Unsigned)
}
