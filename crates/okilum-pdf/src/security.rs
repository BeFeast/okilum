//! Remove PDF encryption with an authenticated credential.

use crate::output::{check_cancel, verification_ink};
use crate::{
    with_engine, write_output, Engine, OpenError, OutputCheck, OutputError, OutputTarget,
    PdfDocument, PublishedOutput,
};
use pdfium_render::prelude::{FPDF_DOCUMENT, FPDF_FILEWRITE};
use secrecy::{ExposeSecret, SecretString};
use std::ffi::{c_int, c_ulong, c_void};
use std::path::Path;
use std::sync::atomic::AtomicBool;

// pdfium-render 0.9.6 keeps the Chromium 8125 bindgen constant private.
// Mirror FPDF_REMOVE_SECURITY from bindgen/pdfium_8125.rs (3 is deprecated).
pub(crate) const FPDF_REMOVE_SECURITY: u32 = 4;

#[derive(Debug)]
pub enum UnlockError {
    Open(OpenError),
    AlreadyUnencrypted,
    OwnerPasswordRequired,
    SaveFailed,
    Output(OutputError),
}

impl std::fmt::Display for UnlockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Open(error) => write!(f, "could not open PDF: {error:?}"),
            Self::AlreadyUnencrypted => f.write_str("the PDF is already unencrypted"),
            Self::OwnerPasswordRequired => f.write_str("the PDF requires its owner password"),
            Self::SaveFailed => f.write_str("PDFium could not save an unlocked copy"),
            Self::Output(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for UnlockError {}

/// Return unlocked PDF bytes. The input must be encrypted and the credential
/// nonempty. If the PDF opens with no password, the owner password is required.
pub fn remove_security(
    bytes: &[u8],
    password: Option<&SecretString>,
) -> Result<Vec<u8>, UnlockError> {
    let source = open_for_unlock(bytes, password)?;
    unlocked_bytes(&source)
}

/// Publish a verified `<stem> (unlocked).pdf` through the safe output writer.
/// `bytes` is the encrypted source snapshot associated with `source_path`.
pub fn save_unlocked_copy(
    source_path: &Path,
    bytes: &[u8],
    password: Option<&SecretString>,
) -> Result<PublishedOutput, UnlockError> {
    save_unlocked_copy_inner(source_path, bytes, password, None)
}

/// Publish an unlocked copy, stopping at the next verification checkpoint if cancelled.
pub fn save_unlocked_copy_with_cancel(
    source_path: &Path,
    bytes: &[u8],
    password: Option<&SecretString>,
    cancel: &AtomicBool,
) -> Result<PublishedOutput, UnlockError> {
    save_unlocked_copy_inner(source_path, bytes, password, Some(cancel))
}

fn save_unlocked_copy_inner(
    source_path: &Path,
    bytes: &[u8],
    password: Option<&SecretString>,
    cancel: Option<&AtomicBool>,
) -> Result<PublishedOutput, UnlockError> {
    let target =
        OutputTarget::tagged_next_to(source_path, "unlocked").map_err(UnlockError::Output)?;
    save_unlocked_to(source_path, &target, bytes, password, cancel)
}

/// Publish at the confirmed new filename with the same readback verification.
pub fn save_unlocked_copy_at(
    source_path: &Path,
    filename: &str,
    bytes: &[u8],
    password: Option<&SecretString>,
) -> Result<PublishedOutput, UnlockError> {
    save_unlocked_to(
        source_path,
        &OutputTarget::ExactNextTo(filename.to_owned()),
        bytes,
        password,
        None,
    )
}

fn save_unlocked_to(
    source_path: &Path,
    target: &OutputTarget,
    bytes: &[u8],
    password: Option<&SecretString>,
    cancel: Option<&AtomicBool>,
) -> Result<PublishedOutput, UnlockError> {
    check_cancel(cancel).map_err(UnlockError::Output)?;
    let source = open_for_unlock(bytes, password)?;
    let original_ink = (0..source.sizes().len())
        .map(|index| {
            check_cancel(cancel)?;
            verification_ink(&source, index)
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(UnlockError::Output)?;
    check_cancel(cancel).map_err(UnlockError::Output)?;
    let proposed = unlocked_bytes(&source)?;
    let mut check = OutputCheck::new()
        .expected_pages(source.sizes().len())
        .with_post_condition(|verified| {
            if verified.document.encryption().is_some() {
                return Err("output PDF is still encrypted".into());
            }
            let document = lopdf::Document::load_mem(verified.bytes)
                .map_err(|error| format!("lopdf could not reopen the unlocked PDF: {error}"))?;
            if document.was_encrypted() || document.trailer.has(b"Encrypt") {
                return Err("output PDF still carries an Encrypt trailer entry".into());
            }
            if let Some(index) = original_ink
                .iter()
                .zip(verified.page_ink)
                .position(|(a, b)| a != b)
            {
                return Err(format!(
                    "unlock changed the ink count on page {}",
                    index + 1
                ));
            }
            Ok(())
        });
    check.cancel = cancel;
    write_output(source_path, target, None, &proposed, check).map_err(UnlockError::Output)
}

fn open_for_unlock(
    bytes: &[u8],
    password: Option<&SecretString>,
) -> Result<PdfDocument, UnlockError> {
    let password = password.filter(|secret| !secret.expose_secret().is_empty());
    let document = PdfDocument::open(bytes.to_vec(), password).map_err(UnlockError::Open)?;
    if document.encryption().is_none() {
        return Err(UnlockError::AlreadyUnencrypted);
    }
    let password = password.ok_or(UnlockError::OwnerPasswordRequired)?;
    match PdfDocument::open(bytes.to_vec(), None) {
        Err(OpenError::NeedsPassword) => {}
        Err(error) => return Err(UnlockError::Open(error)),
        Ok(_) => {
            // PDFium's permission flags cannot prove the credential's role.
            // Verify the owner credential independently for passwordless-open PDFs.
            authenticate_owner(bytes, password)?;
        }
    }
    Ok(document)
}

fn authenticate_owner(bytes: &[u8], password: &SecretString) -> Result<(), UnlockError> {
    let mut document =
        lopdf::Document::load_mem(bytes).map_err(|_| UnlockError::Open(OpenError::Unreadable))?;
    // lopdf automatically decrypts documents that have an empty user password.
    // Restore its recorded encryption dictionary for owner authentication.
    if let Some(state) = &document.encryption_state {
        let dictionary = state
            .encode()
            .map_err(|_| UnlockError::Open(OpenError::Unreadable))?;
        let id = document.add_object(dictionary);
        document.trailer.set("Encrypt", id);
    }
    document
        .authenticate_owner_password(password.expose_secret())
        .map_err(|_| UnlockError::OwnerPasswordRequired)
}

fn unlocked_bytes(source: &PdfDocument) -> Result<Vec<u8>, UnlockError> {
    with_engine(|engine| {
        let handle = engine.document_handle(source.id())?;
        save_as_copy(engine, handle, FPDF_REMOVE_SECURITY)
    })
    .map_err(UnlockError::Open)?
    .ok_or(UnlockError::SaveFailed)
}

#[repr(C)]
struct MemoryWriter {
    base: FPDF_FILEWRITE,
    bytes: Vec<u8>,
}

unsafe extern "C" fn write_block(
    writer: *mut FPDF_FILEWRITE,
    data: *const c_void,
    size: c_ulong,
) -> c_int {
    if size == 0 {
        return 1;
    }
    // SAFETY: PDFium supplies the live first field of MemoryWriter and size
    // readable bytes, valid only for this synchronous callback.
    let writer = unsafe { &mut *writer.cast::<MemoryWriter>() };
    let data = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size as usize) };
    if writer.bytes.try_reserve(data.len()).is_err() {
        return 0;
    }
    writer.bytes.extend_from_slice(data);
    1
}

pub(crate) fn save_as_copy(engine: &Engine, handle: FPDF_DOCUMENT, flags: u32) -> Option<Vec<u8>> {
    let mut writer = MemoryWriter {
        base: FPDF_FILEWRITE {
            version: 1,
            WriteBlock: Some(write_block),
        },
        bytes: Vec::new(),
    };
    // SAFETY: The handle is live on the engine thread and PDFium borrows the
    // writer only until this call returns.
    let saved = unsafe {
        engine
            .bindings()
            .FPDF_SaveAsCopy(handle, &mut writer.base, flags as _)
    };
    (saved != 0).then_some(writer.bytes)
}

#[cfg(test)]
mod tests;
