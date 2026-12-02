//! Signature and usage-rights detection shared by every PDF write that
//! rewrites a whole file (#3410 in-place Replace, #3413 forms).
//!
//! A full rewrite invalidates every digital signature and every usage-rights
//! (UR3) or certification (DocMDP) grant, so callers refuse it unless
//! [`scan_signatures`] returns [`SignatureScan::Clean`]. The scan reads the
//! file with lopdf, an independent parser that unpacks compressed object
//! streams and decodes `#xx` name escapes, and looks for:
//!
//! - signature fields in the AcroForm field tree, recursively through
//!   `/Kids`, with `/FT` inherited from parent fields;
//! - signature widgets on pages whose field is missing from the tree;
//! - signature values anywhere in the file (`/Type /Sig` or
//!   `/DocTimeStamp`, or a `/ByteRange`), even if nothing references them;
//! - catalog permissions (`/Perms` with `/DocMDP`, `/UR3` or `/UR`) and a
//!   nonzero AcroForm `/SigFlags`.
//!
//! A file lopdf cannot read, or an encrypted one, is
//! [`SignatureScan::Uncertain`]: the signed status is unknown, which callers
//! treat like a signature.

use lopdf::{Dictionary, Document, Object};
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
    if document.was_encrypted() || document.trailer.has(b"Encrypt") {
        return SignatureScan::Uncertain("the file is encrypted".into());
    }
    let mut findings = SignatureFindings::default();
    let catalog = match document.catalog() {
        Ok(catalog) => catalog,
        Err(error) => return SignatureScan::Uncertain(format!("no readable catalog: {error}")),
    };

    if let Some(perms) = dict_at(&document, catalog, b"Perms") {
        for (key, _) in perms.iter() {
            match decoded(key).as_slice() {
                b"DocMDP" => findings.doc_mdp = true,
                b"UR3" | b"UR" => findings.usage_rights = true,
                _ => {}
            }
        }
    }

    let mut fields_seen = HashSet::new();
    if let Some(acroform) = dict_at(&document, catalog, b"AcroForm") {
        findings.sig_flags = value(&document, acroform, b"SigFlags")
            .and_then(|flags| flags.as_i64().ok())
            .unwrap_or(0);
        if let Some(Object::Array(fields)) = value(&document, acroform, b"Fields") {
            // (field, `/FT /Sig` inherited from a parent, listed in /Fields)
            let mut stack: Vec<(&Object, bool, bool)> =
                fields.iter().map(|f| (f, false, true)).collect();
            while let Some((field, parent_sig, top)) = stack.pop() {
                if let Ok(id) = field.as_reference() {
                    if !fields_seen.insert(id) {
                        continue; // a cycle or a field listed twice
                    }
                }
                let Some(dict) = resolve(&document, field).and_then(|o| o.as_dict().ok()) else {
                    continue;
                };
                let is_sig = match value(&document, dict, b"FT") {
                    Some(ft) => is_name(ft, b"Sig"),
                    None => parent_sig,
                };
                let mut field_kids = false;
                if let Some(Object::Array(kids)) = value(&document, dict, b"Kids") {
                    for kid in kids {
                        field_kids |= resolve(&document, kid)
                            .and_then(|k| k.as_dict().ok())
                            .is_some_and(|k| value(&document, k, b"T").is_some());
                        stack.push((kid, is_sig, false));
                    }
                }
                // A terminal field: listed in /Fields or named, and not a
                // parent of named fields. Nameless kids are its widgets.
                let field = (top || value(&document, dict, b"T").is_some()) && !field_kids;
                if is_sig && field {
                    findings.signature_fields += 1;
                    if value(&document, dict, b"V").is_some_and(|v| !matches!(v, Object::Null)) {
                        findings.signed_fields += 1;
                    }
                }
            }
        }
    }

    // Widgets on pages that are signature fields but missing from the tree.
    for page in document.get_pages().into_values() {
        let Ok(page) = document.get_dictionary(page) else {
            continue;
        };
        let Some(Object::Array(annots)) = value(&document, page, b"Annots") else {
            continue;
        };
        for annot in annots {
            if annot
                .as_reference()
                .is_ok_and(|id| fields_seen.contains(&id))
            {
                continue;
            }
            let Some(dict) = resolve(&document, annot).and_then(|o| o.as_dict().ok()) else {
                continue;
            };
            if inherited_sig(&document, dict) {
                findings.signature_fields += 1;
                if value(&document, dict, b"V").is_some_and(|v| !matches!(v, Object::Null)) {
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
        let typed = dict
            .get(b"Type")
            .ok()
            .is_some_and(|t| is_name(t, b"Sig") || is_name(t, b"DocTimeStamp"));
        if typed || has_key(dict, b"ByteRange") {
            findings.signature_values += 1;
        }
    }

    if findings.is_empty() {
        SignatureScan::Clean
    } else {
        SignatureScan::Signed(findings)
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
    let raw = dict.get(key).ok().or_else(|| {
        dict.iter()
            .find(|(k, _)| decoded(k).as_slice() == key)
            .map(|(_, v)| v)
    })?;
    resolve(document, raw)
}

fn dict_at<'d>(document: &'d Document, dict: &'d Dictionary, key: &[u8]) -> Option<&'d Dictionary> {
    value(document, dict, key).and_then(|o| o.as_dict().ok())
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
