//! Thread-safe document handle backed by the process-wide PDFium registry.

use crate::engine::{close_later, with_engine};
use crate::render::PageSize;
use lopdf::{Dictionary, Document, Object};
use secrecy::{ExposeSecret, SecretString};
use std::collections::HashSet;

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
    Ok(inspect_signatures(bytes, password)? != SignatureStatus::Unsigned)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SignatureStatus {
    Unsigned,
    Signed,
    ReadOnlyCertification,
}

pub(crate) fn inspect_signatures(
    bytes: &[u8],
    password: Option<&SecretString>,
) -> Result<SignatureStatus, OpenError> {
    let options = password
        .map(|pw| lopdf::LoadOptions::with_password(pw.expose_secret()))
        .unwrap_or_default();
    let doc = Document::load_mem_with_options(bytes, options).map_err(|_| OpenError::Unreadable)?;
    if doc.is_encrypted() {
        return Err(OpenError::Unreadable);
    }
    structural_signatures(&doc).map_err(|_| OpenError::Unreadable)
}

fn structural_signatures(doc: &Document) -> lopdf::Result<SignatureStatus> {
    let catalog = doc.catalog()?;
    if catalog.has(b"Perms") {
        let perms = catalog.get_deref(b"Perms", doc)?.as_dict()?;
        if perms.has(b"DocMDP") {
            let certification = perms.get_deref(b"DocMDP", doc)?.as_dict()?;
            if forbids_changes(doc, certification)? {
                return Ok(SignatureStatus::ReadOnlyCertification);
            }
        }
        if !perms.is_empty() {
            return Ok(SignatureStatus::Signed);
        }
    }
    // PDFium counts /FT /Sig fields even if they have no signature value.
    if signed_form_field(doc, catalog)?
        || doc.objects.values().any(|object| {
            object
                .as_dict()
                .is_ok_and(|dict| is_signature_dictionary(doc, dict))
        })
    {
        return Ok(SignatureStatus::Signed);
    }
    Ok(SignatureStatus::Unsigned)
}

fn forbids_changes(doc: &Document, certification: &Dictionary) -> lopdf::Result<bool> {
    if !certification.has(b"Reference") {
        return Ok(false);
    }
    for reference in certification.get_deref(b"Reference", doc)?.as_array()? {
        let entry = doc.dereference(reference)?.1.as_dict()?;
        if entry.get_deref(b"TransformMethod", doc)?.as_name()? == b"DocMDP" {
            let params = entry.get_deref(b"TransformParams", doc)?.as_dict()?;
            if params.has(b"P") && params.get_deref(b"P", doc)?.as_i64()? == 1 {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn signed_form_field(doc: &Document, catalog: &Dictionary) -> lopdf::Result<bool> {
    if !catalog.has(b"AcroForm") {
        return Ok(false);
    }
    let form = catalog.get_deref(b"AcroForm", doc)?.as_dict()?;
    if !form.has(b"Fields") {
        return Ok(false);
    }
    let roots = form.get_deref(b"Fields", doc)?.as_array()?;
    let mut pending: Vec<_> = roots.iter().map(|field| (field, false)).collect();
    let mut visited = HashSet::new();
    while let Some((field, inherits_sig)) = pending.pop() {
        let (id, resolved) = doc.dereference(field)?;
        if id.is_some_and(|id| !visited.insert((id, inherits_sig))) {
            continue;
        }
        let dict = resolved.as_dict()?;
        let is_sig = if dict.has(b"FT") {
            dict.get_deref(b"FT", doc)?.as_name()? == b"Sig"
        } else {
            inherits_sig
        };
        if is_sig && dict.has(b"V") && dict.get_deref(b"V", doc)?.as_dict().is_ok() {
            return Ok(true);
        }
        if dict.has(b"Kids") {
            pending.extend(
                dict.get_deref(b"Kids", doc)?
                    .as_array()?
                    .iter()
                    .map(|kid| (kid, is_sig)),
            );
        }
    }
    Ok(false)
}

fn is_signature_dictionary(doc: &Document, dict: &Dictionary) -> bool {
    dict.get_deref(b"Type", doc)
        .and_then(Object::as_name)
        .is_ok_and(|name| name == b"DocTimeStamp")
        || (dict
            .get_deref(b"ByteRange", doc)
            .and_then(Object::as_array)
            .is_ok()
            && dict
                .get_deref(b"Contents", doc)
                .is_ok_and(|obj| matches!(obj, Object::String(..))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    #[test]
    fn structural_parse_failure_is_unreadable() {
        assert_eq!(
            inspect_signatures(b"not a PDF", None),
            Err(OpenError::Unreadable)
        );
    }

    #[test]
    fn nested_signature_field_can_inherit_its_type() {
        let mut doc =
            Document::load_mem(&crate::fixture::pdf(&[(200., 200., [1., 0., 0.])])).unwrap();
        let signature = doc.add_object(dictionary! { "Name" => Object::string_literal("Signer") });
        let field = doc.add_object(dictionary! { "V" => signature });
        let root = doc.add_object(dictionary! {
            "FT" => Object::Name(b"Sig".to_vec()),
            "Kids" => vec![Object::Reference(field)],
        });
        doc.catalog_mut().unwrap().set(
            "AcroForm",
            dictionary! {
                "Fields" => vec![Object::Reference(root)],
            },
        );

        assert_eq!(
            structural_signatures(&doc).unwrap(),
            SignatureStatus::Signed
        );
    }
}
