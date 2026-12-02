//! Thread-safe document handle backed by the process-wide PDFium registry.

use crate::engine::{close_later, with_engine};
use crate::render::PageSize;
use lopdf::{Dictionary, Document, Object, ObjectId};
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
    if let Some(perms) = optional_entry(doc, catalog, b"Perms")? {
        let mut signed = false;
        for (key, value) in perms.as_dict()?.iter() {
            let Some((_, value)) = resolve_optional(doc, value)? else {
                continue;
            };
            if key == b"DocMDP" && forbids_changes(doc, value.as_dict()?)? {
                return Ok(SignatureStatus::ReadOnlyCertification);
            }
            signed = true;
        }
        if signed {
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

fn resolve_optional<'a>(
    doc: &'a Document,
    object: &'a Object,
) -> lopdf::Result<Option<(Option<ObjectId>, &'a Object)>> {
    match doc.dereference(object) {
        // PDF treats references to nonexistent objects as null.
        Ok((_, Object::Null)) | Err(lopdf::Error::ObjectNotFound(_)) => Ok(None),
        Ok(resolved) => Ok(Some(resolved)),
        Err(error) => Err(error),
    }
}

fn optional_entry<'a>(
    doc: &'a Document,
    dict: &'a Dictionary,
    key: &[u8],
) -> lopdf::Result<Option<&'a Object>> {
    match dict.get(key) {
        Ok(object) => Ok(resolve_optional(doc, object)?.map(|(_, value)| value)),
        Err(lopdf::Error::DictKey(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

fn forbids_changes(doc: &Document, certification: &Dictionary) -> lopdf::Result<bool> {
    let Some(references) = optional_entry(doc, certification, b"Reference")? else {
        return Ok(false);
    };
    for reference in references.as_array()? {
        let Some((_, entry)) = resolve_optional(doc, reference)? else {
            continue;
        };
        let entry = entry.as_dict()?;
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
    let Some(form) = optional_entry(doc, catalog, b"AcroForm")? else {
        return Ok(false);
    };
    let Some(roots) = optional_entry(doc, form.as_dict()?, b"Fields")? else {
        return Ok(false);
    };
    let mut pending: Vec<_> = roots
        .as_array()?
        .iter()
        .map(|field| (field, false))
        .collect();
    let mut visited = HashSet::new();
    while let Some((field, inherits_sig)) = pending.pop() {
        let Some((id, resolved)) = resolve_optional(doc, field)? else {
            continue;
        };
        if id.is_some_and(|id| !visited.insert((id, inherits_sig))) {
            continue;
        }
        let dict = resolved.as_dict()?;
        let is_sig = match optional_entry(doc, dict, b"FT")? {
            Some(field_type) => field_type.as_name()? == b"Sig",
            None => inherits_sig,
        };
        if is_sig {
            if let Some(value) = optional_entry(doc, dict, b"V")? {
                value.as_dict()?;
                return Ok(true);
            }
        }
        if let Some(kids) = optional_entry(doc, dict, b"Kids")? {
            pending.extend(kids.as_array()?.iter().map(|kid| (kid, is_sig)));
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
            "Kids" => vec![
                Object::Reference(field),
                Object::Null,
                Object::Reference((99999, 0)),
            ],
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

    #[test]
    fn absent_permissions_are_unsigned_but_a_live_doc_mdp_reference_is_enforced() {
        let mut doc =
            Document::load_mem(&crate::fixture::pdf(&[(200., 200., [1., 0., 0.])])).unwrap();
        let missing = Object::Reference((99999, 0));
        for absent in [Object::Null, missing.clone()] {
            doc.catalog_mut().unwrap().set("Perms", absent.clone());
            assert_eq!(
                structural_signatures(&doc).unwrap(),
                SignatureStatus::Unsigned
            );
            doc.catalog_mut()
                .unwrap()
                .set("Perms", dictionary! { "DocMDP" => absent.clone() });
            assert_eq!(
                structural_signatures(&doc).unwrap(),
                SignatureStatus::Unsigned
            );
            doc.catalog_mut().unwrap().set(
                "Perms",
                dictionary! { "DocMDP" => dictionary! { "Reference" => absent } },
            );
            assert_eq!(
                structural_signatures(&doc).unwrap(),
                SignatureStatus::Signed
            );
        }

        let doc_mdp = dictionary! {
            "TransformMethod" => Object::Name(b"DocMDP".to_vec()),
            "TransformParams" => dictionary! { "P" => 1 },
        };
        doc.catalog_mut().unwrap().set(
            "Perms",
            dictionary! {
                "DocMDP" => dictionary! {
                    "Reference" => vec![Object::Null, missing, Object::Dictionary(doc_mdp)],
                },
            },
        );
        assert_eq!(
            structural_signatures(&doc).unwrap(),
            SignatureStatus::ReadOnlyCertification
        );
    }
}

#[cfg(test)]
#[test]
fn signature_detector_edge_cases() {
    use crate::signatures::scan_signatures;
    use lopdf::dictionary;

    // (case, AcroForm Fields, catalog Perms, orphan object, replace-safe, write status)
    let missing = Object::Reference((99999, 0));
    let cert = |include_method| {
        let mut entry = dictionary! { "TransformParams" => dictionary! { "P" => 1 } };
        if include_method {
            entry.set("TransformMethod", Object::Name(b"DocMDP".to_vec()));
        }
        dictionary! {
            "DocMDP" => dictionary! {
                "Reference" => vec![Object::Null, missing.clone(), Object::Dictionary(entry)],
            },
        }
    };
    let sig_field = |value| dictionary! { "FT" => Object::Name(b"Sig".to_vec()), "V" => value };
    let cases = [
        (
            "null Fields and Perms",
            Object::Null,
            Object::Null,
            None,
            true,
            SignatureStatus::Unsigned,
        ),
        (
            "dangling /V and null /Kids entry",
            vec![Object::Dictionary(dictionary! {
                "Kids" => vec![Object::Null, Object::Dictionary(dictionary! {
                    "T" => Object::string_literal("Signer"),
                    "FT" => Object::Name(b"Sig".to_vec()),
                    "V" => missing.clone(),
                })],
            })]
            .into(),
            Object::Null,
            None,
            false,
            SignatureStatus::Unsigned,
        ),
        (
            "null /Kids and a signed nameless child",
            vec![Object::Dictionary(dictionary! {
                "FT" => Object::Name(b"Sig".to_vec()),
                "Kids" => vec![Object::Null, Object::Dictionary(dictionary! {
                    "V" => dictionary! { "Name" => Object::string_literal("Signer") },
                })],
            })]
            .into(),
            Object::Null,
            None,
            false,
            SignatureStatus::Signed,
        ),
        (
            "null /V and null /Reference",
            vec![Object::Dictionary(sig_field(Object::Null))].into(),
            dictionary! { "DocMDP" => dictionary! { "Reference" => Object::Null } }.into(),
            None,
            false,
            SignatureStatus::Signed,
        ),
        (
            "dangling DocMDP",
            Object::Null,
            dictionary! { "DocMDP" => missing.clone() }.into(),
            None,
            false,
            SignatureStatus::Signed,
        ),
        (
            "DocMDP P=1",
            Object::Null,
            cert(true).into(),
            None,
            false,
            SignatureStatus::ReadOnlyCertification,
        ),
        (
            "DocMDP P=1 without TransformMethod",
            Object::Null,
            cert(false).into(),
            None,
            false,
            SignatureStatus::ReadOnlyCertification,
        ),
        (
            "orphan /Type /Sig without ByteRange",
            Object::Null,
            Object::Null,
            Some(dictionary! { "Type" => Object::Name(b"Sig".to_vec()) }),
            false,
            SignatureStatus::Signed,
        ),
        (
            "live permission with unrecognized key",
            Object::Null,
            dictionary! { "Custom" => dictionary! {} }.into(),
            None,
            false,
            SignatureStatus::Signed,
        ),
    ];
    let mut disagreements = Vec::new();
    for (name, fields, perms, orphan, clean, status) in cases {
        let mut doc =
            Document::load_mem(&crate::fixture::pdf(&[(200., 200., [1., 0., 0.])])).unwrap();
        let catalog = doc.catalog_mut().unwrap();
        catalog.set("AcroForm", dictionary! { "Fields" => fields });
        catalog.set("Perms", perms);
        if let Some(orphan) = orphan {
            doc.add_object(orphan);
        }
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let actual = (
            scan_signatures(&bytes).is_clean(),
            inspect_signatures(&bytes, None),
        );
        let expected = (clean, Ok(status));
        if actual != expected {
            disagreements.push(format!("{name}: got {actual:?}, expected {expected:?}"));
        }
    }
    assert!(disagreements.is_empty(), "{}", disagreements.join("\n"));
}
