//! Signature and usage-rights detection shared by PDF write operations.
//!
//! A full rewrite invalidates every digital signature and every usage-rights
//! (UR3) or certification (DocMDP) grant. In-place Replace requires a clean
//! scan, form writes use the signature and certification status, and page
//! operations warn when a new file would lose signatures. The scan uses
//! lopdf to unpack compressed object streams and decode name escapes:
//!
//! - signature fields in the AcroForm field tree, recursively through
//!   `/Kids`, with `/FT` inherited from parent fields;
//! - signature widgets on pages whose field is missing from the tree;
//! - signature values anywhere in the file (`/Type /Sig` or
//!   `/DocTimeStamp`, or a `/ByteRange`), even if nothing references them;
//! - catalog permissions (including DocMDP's modification policy) and a
//!   nonzero AcroForm `/SigFlags`.
//!
//! An unreadable signature structure has unknown signed status. Replace also
//! treats any encrypted file as unknown. Form writes can scan after decryption.

use crate::doc::OpenError;
use lopdf::{Dictionary, Document, Object, ObjectId};
use secrecy::{ExposeSecret, SecretString};
use std::collections::HashSet;

/// What [`scan_signatures`] found. Every count is zero for a clean file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SignatureFindings {
    /// Fields with `/FT /Sig` (own or inherited), signed or not.
    pub signature_fields: usize,
    /// Signature fields with a value (`/V`): signed.
    pub signed_fields: usize,
    /// Signature value dictionaries (`/Type /Sig`, `/DocTimeStamp`, or with
    /// a `/ByteRange`) anywhere in the file.
    pub signature_values: usize,
    /// The catalog's `/Perms` has `/DocMDP` (a certification signature).
    pub doc_mdp: bool,
    /// The catalog's `/Perms` has `/UR3` or `/UR` (usage rights).
    pub usage_rights: bool,
    /// The catalog has another live entry in `/Perms`.
    pub other_permissions: bool,
    /// The AcroForm `/SigFlags` value, 0 when absent.
    pub sig_flags: i64,
}

impl SignatureFindings {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// The signed status of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignatureScan {
    /// No signature field, signature value or usage right.
    Clean,
    /// Something a full rewrite would invalidate (or an empty signature
    /// field, whose form the rewrite would drop).
    Signed(SignatureFindings),
    /// The file could not be read independently; signed status unknown.
    Uncertain(String),
}

impl SignatureScan {
    pub fn is_clean(&self) -> bool {
        matches!(self, Self::Clean)
    }
}

/// Scan `bytes` for signatures and usage rights. See the module docs.
pub fn scan_signatures(bytes: &[u8]) -> SignatureScan {
    let document = match Document::load_mem(bytes) {
        Ok(document) => document,
        Err(error) => return SignatureScan::Uncertain(format!("lopdf cannot read it: {error}")),
    };
    scan_document_signatures(&document)
}

/// Scan an already-loaded `lopdf::Document` for signatures and usage rights.
pub(crate) fn scan_document_signatures(document: &Document) -> SignatureScan {
    if document.was_encrypted() || document.trailer.has(b"Encrypt") {
        return SignatureScan::Uncertain("the file is encrypted".into());
    }
    match scan_document(document) {
        Ok(scan) if scan.findings.is_empty() => SignatureScan::Clean,
        Ok(scan) => SignatureScan::Signed(scan.findings),
        Err(error) => SignatureScan::Uncertain(format!("cannot inspect signatures: {error}")),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SignatureStatus {
    Unsigned,
    Signed,
    ReadOnlyCertification,
}

/// The same structural scan used for Replace, with password support and
/// certification details for new-file operations and incremental form fills.
pub(crate) fn signature_status(
    bytes: &[u8],
    password: Option<&SecretString>,
) -> Result<SignatureStatus, OpenError> {
    let options = password
        .map(|pw| lopdf::LoadOptions::with_password(pw.expose_secret()))
        .unwrap_or_default();
    let document =
        Document::load_mem_with_options(bytes, options).map_err(|_| OpenError::Unreadable)?;
    if document.is_encrypted() {
        return Err(OpenError::Unreadable);
    }
    scan_document(&document)
        .map(|scan| scan.status())
        .map_err(|_| OpenError::Unreadable)
}

#[derive(Default)]
struct DocumentSignatures {
    findings: SignatureFindings,
    read_only_certification: bool,
}

impl DocumentSignatures {
    fn status(&self) -> SignatureStatus {
        let findings = &self.findings;
        if self.read_only_certification {
            SignatureStatus::ReadOnlyCertification
        } else if findings.signed_fields > 0
            || findings.signature_values > 0
            || findings.doc_mdp
            || findings.usage_rights
            || findings.other_permissions
        {
            SignatureStatus::Signed
        } else {
            // Empty fields and SigFlags alone are enough to forbid Replace,
            // which drops the form, but do not establish a digital signature.
            SignatureStatus::Unsigned
        }
    }
}

fn scan_document(document: &Document) -> lopdf::Result<DocumentSignatures> {
    let catalog = document.catalog()?;
    let mut scan = DocumentSignatures::default();
    let findings = &mut scan.findings;
    if let Some(perms) = optional_entry(document, catalog, b"Perms")? {
        for (key, object) in perms.as_dict()?.iter() {
            match decoded(key).as_slice() {
                b"DocMDP" => {
                    findings.doc_mdp = true;
                    if let Some((_, certification)) = resolve_optional(document, object)? {
                        scan.read_only_certification |=
                            forbids_changes(document, certification.as_dict()?)?;
                    }
                }
                b"UR3" | b"UR" => findings.usage_rights = true,
                _ => findings.other_permissions |= resolve_optional(document, object)?.is_some(),
            }
        }
    }

    let mut fields_seen = HashSet::new();
    if let Some(acroform) = optional_entry(document, catalog, b"AcroForm")? {
        let acroform = acroform.as_dict()?;
        findings.sig_flags = value(document, acroform, b"SigFlags")
            .and_then(|flags| flags.as_i64().ok())
            .unwrap_or(0);
        if let Some(fields) = optional_entry(document, acroform, b"Fields")? {
            let mut visited = HashSet::new();
            let mut stack: Vec<_> = fields
                .as_array()?
                .iter()
                .map(|f| (f, false, true))
                .collect();
            while let Some((field, parent_sig, top)) = stack.pop() {
                let Some((id, field)) = resolve_optional(document, field)? else {
                    continue;
                };
                if let Some(id) = id {
                    fields_seen.insert(id);
                    if !visited.insert((id, parent_sig)) {
                        continue;
                    }
                }
                let dict = field.as_dict()?;
                let is_sig = match optional_entry(document, dict, b"FT")? {
                    Some(ft) => decoded(ft.as_name()?) == b"Sig",
                    None => parent_sig,
                };
                let mut field_kids = false;
                if let Some(kids) = optional_entry(document, dict, b"Kids")? {
                    for kid in kids.as_array()? {
                        field_kids |= resolve(document, kid)
                            .and_then(|k| k.as_dict().ok())
                            .is_some_and(|k| value(document, k, b"T").is_some());
                        stack.push((kid, is_sig, false));
                    }
                }
                // A terminal field is listed in /Fields or named, and not
                // a parent of named fields. Also examine /V on other nodes:
                // a nameless child can inherit the type and carry a signature.
                if is_sig {
                    let signed = optional_entry(document, dict, b"V")?
                        .map(Object::as_dict)
                        .transpose()?
                        .is_some();
                    let terminal = (top || value(document, dict, b"T").is_some()) && !field_kids;
                    findings.signature_fields += usize::from(terminal || signed);
                    findings.signed_fields += usize::from(signed);
                }
            }
        }
    }

    // Widgets on pages that are signature fields but missing from the tree.
    for page in document.get_pages().into_values() {
        let Ok(page) = document.get_dictionary(page) else {
            continue;
        };
        let Some(Object::Array(annots)) = value(document, page, b"Annots") else {
            continue;
        };
        for annot in annots {
            if annot
                .as_reference()
                .is_ok_and(|id| fields_seen.contains(&id))
            {
                continue;
            }
            let Some(dict) = resolve(document, annot).and_then(|o| o.as_dict().ok()) else {
                continue;
            };
            if inherited_sig(document, dict) {
                findings.signature_fields += 1;
                if value(document, dict, b"V").is_some_and(|v| !matches!(v, Object::Null)) {
                    findings.signed_fields += 1;
                }
            }
        }
    }

    // Signature values anywhere, referenced or not, including in streams'
    // dictionaries and in object streams (lopdf unpacks them on load).
    for object in document.objects.values() {
        let dict = match object {
            Object::Dictionary(dict) => dict,
            Object::Stream(stream) => &stream.dict,
            _ => continue,
        };
        let typed = value(document, dict, b"Type")
            .is_some_and(|t| is_name(t, b"Sig") || is_name(t, b"DocTimeStamp"));
        if typed || has_key(dict, b"ByteRange") {
            findings.signature_values += 1;
        }
    }

    Ok(scan)
}

fn forbids_changes(document: &Document, certification: &Dictionary) -> lopdf::Result<bool> {
    let Some(references) = optional_entry(document, certification, b"Reference")? else {
        return Ok(false);
    };
    let mut missing_method = false;
    for reference in references.as_array()? {
        let Some((_, entry)) = resolve_optional(document, reference)? else {
            continue;
        };
        let entry = entry.as_dict()?;
        let method = optional_entry(document, entry, b"TransformMethod")?;
        if let Some(method) = method {
            if decoded(method.as_name()?) != b"DocMDP" {
                continue;
            }
        }
        // The enclosing /Perms /DocMDP already identifies the certification.
        // Honor an explicit P=1 even if its reference omits TransformMethod.
        let params = optional_entry(document, entry, b"TransformParams")?;
        if let Some(params) = params {
            let params = params.as_dict()?;
            if let Some(permission) = raw_entry(params, b"P") {
                if document.dereference(permission)?.1.as_i64()? == 1 {
                    return Ok(true);
                }
            }
        } else if method.is_some() {
            return Err(lopdf::Error::DictKey("TransformParams".into()));
        }
        missing_method |= method.is_none();
    }
    if missing_method {
        return Err(lopdf::Error::DictKey("TransformMethod".into()));
    }
    Ok(false)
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
    match raw_entry(dict, key) {
        Some(object) => Ok(resolve_optional(doc, object)?.map(|(_, value)| value)),
        None => Ok(None),
    }
}

/// `/FT /Sig` on `dict` or inherited through `/Parent`.
fn inherited_sig<'d>(document: &'d Document, mut dict: &'d Dictionary) -> bool {
    let mut seen = HashSet::new();
    loop {
        if let Some(ft) = value(document, dict, b"FT") {
            return is_name(ft, b"Sig");
        }
        let Ok(parent) = dict.get(b"Parent") else {
            return false;
        };
        if let Ok(id) = parent.as_reference() {
            if !seen.insert(id) {
                return false;
            }
        }
        match resolve(document, parent).and_then(|o| o.as_dict().ok()) {
            Some(parent) => dict = parent,
            None => return false,
        }
    }
}

/// Follow references (bounded) to a direct object.
pub(crate) fn resolve<'d>(document: &'d Document, mut object: &'d Object) -> Option<&'d Object> {
    for _ in 0..32 {
        match object {
            Object::Reference(id) => object = document.get_object(*id).ok()?,
            other => return Some(other),
        }
    }
    None
}

/// The resolved value of `key` in `dict`, matching escaped spellings too.
pub(crate) fn value<'d>(
    document: &'d Document,
    dict: &'d Dictionary,
    key: &[u8],
) -> Option<&'d Object> {
    resolve(document, raw_entry(dict, key)?)
}

fn raw_entry<'a>(dict: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    dict.get(key).ok().or_else(|| {
        dict.iter()
            .find(|(k, _)| decoded(k).as_slice() == key)
            .map(|(_, v)| v)
    })
}

fn has_key(dict: &Dictionary, key: &[u8]) -> bool {
    dict.iter().any(|(k, _)| decoded(k).as_slice() == key)
}

fn is_name(object: &Object, name: &[u8]) -> bool {
    object
        .as_name()
        .is_ok_and(|actual| decoded(actual).as_slice() == name)
}

/// A PDF name with any `#xx` escapes decoded. lopdf decodes them while
/// parsing; this keeps the scan correct if a parser version does not.
pub(crate) fn decoded(name: &[u8]) -> Vec<u8> {
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(name.len());
    let mut i = 0;
    while i < name.len() {
        if name[i] == b'#' && i + 2 < name.len() {
            if let (Some(h), Some(l)) = (hex(name[i + 1]), hex(name[i + 2])) {
                out.push(h << 4 | l);
                i += 3;
                continue;
            }
        }
        out.push(name[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    #[test]
    fn structural_parse_failure_is_unreadable() {
        assert_eq!(
            signature_status(b"not a PDF", None),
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
            scan_document(&doc).unwrap().status(),
            SignatureStatus::Signed
        );
    }

    #[test]
    fn absent_permissions_are_unsigned_but_a_doc_mdp_marker_is_detected() {
        let mut doc =
            Document::load_mem(&crate::fixture::pdf(&[(200., 200., [1., 0., 0.])])).unwrap();
        let missing = Object::Reference((99999, 0));
        for absent in [Object::Null, missing.clone()] {
            doc.catalog_mut().unwrap().set("Perms", absent.clone());
            assert_eq!(
                scan_document(&doc).unwrap().status(),
                SignatureStatus::Unsigned
            );
            doc.catalog_mut()
                .unwrap()
                .set("Perms", dictionary! { "DocMDP" => absent.clone() });
            assert_eq!(
                scan_document(&doc).unwrap().status(),
                SignatureStatus::Signed
            );
            doc.catalog_mut().unwrap().set(
                "Perms",
                dictionary! { "DocMDP" => dictionary! { "Reference" => absent } },
            );
            assert_eq!(
                scan_document(&doc).unwrap().status(),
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
            scan_document(&doc).unwrap().status(),
            SignatureStatus::ReadOnlyCertification
        );
    }
}

#[cfg(test)]
#[test]
fn signature_detector_edge_cases() {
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
            signature_status(&bytes, None),
        );
        let expected = (clean, Ok(status));
        if actual != expected {
            disagreements.push(format!("{name}: got {actual:?}, expected {expected:?}"));
        }
    }
    assert!(disagreements.is_empty(), "{}", disagreements.join("\n"));
}
