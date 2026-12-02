//! Catalog writer for page operations (#3411): the step after PDFium's save
//! that puts back what the new catalog cannot carry by itself.
//!
//! PDFium imports pages into a fresh document whose catalog has only
//! `/Pages`. This step reads that save with lopdf and appends one incremental
//! update (the PDFium bytes stay as they are) that:
//!
//! - **keeps layers**: copies each layered source's `/OCProperties` and
//!   remaps its optional content groups to the objects PDFium imported. The
//!   imported pages are walked next to their source pages; every pair of
//!   visited objects must agree shallowly (kind, keys, `/Type`, stream
//!   bytes). A group PDFium copied once per import chunk is merged into one
//!   object, and every page `/Properties` is rebuilt from its source page
//!   (PDFium's import does not remap keys such as `/First`). A merge combines
//!   the default configurations (see [`combine`]). Afterwards no page may
//!   reach an optional content group outside the copied set;
//! - **relinks internal links** that PDFium's import could not remap (a target
//!   in another import chunk, or a link cycle): PDFium tags them, and the
//!   destination of the source link is written with its page reference
//!   replaced by the output page;
//! - **keeps `/Lang`, `/ViewerPreferences` and `/OutputIntents`**, copied
//!   when the output has one source, or when every merged source has an
//!   equal value.
//!
//! In-place Replace also restores single-source assets and navigation.

pub(crate) mod replacement;

use crate::signatures::{decoded, resolve, value};
use lopdf::{Dictionary, Document, IncrementalDocument, Object, ObjectId, Stream};
use std::collections::{BTreeSet, HashMap, HashSet};

/// The annotation key PDFium sets on a link this step must relink. Its value
/// is the index into [`CatalogPlan::relinks`].
pub(crate) const RELINK_KEY: &str = "OkilumRelink";

/// Upper bound on objects copied from one source, and on nesting depth.
const COPY_BUDGET: usize = 100_000;
const MAX_DEPTH: usize = 256;
/// Upper bound on a decoded stream compared by the page walk.
const MAX_STREAM_BYTES: usize = 256 << 20;

/// Catalog entries copied when the sources agree on them.
pub(crate) const COPIED_KEYS: [&[u8]; 3] = [b"Lang", b"ViewerPreferences", b"OutputIntents"];

/// One source (a part of the output) as this step sees it.
pub(crate) struct PartSource<'a> {
    /// The source parsed by lopdf, `None` if lopdf cannot read it.
    pub document: Option<&'a Document>,
    /// The source has optional content (`/OCProperties`).
    pub layered: bool,
}

/// A link PDFium could not remap; its annotation carries [`RELINK_KEY`].
#[derive(Debug, Clone)]
pub(crate) struct Relink {
    pub part: usize,
    /// Output page the link is on.
    pub page: usize,
    /// Zero-based source page and annotation index of the link.
    pub source_page: usize,
    pub source_annot: usize,
    /// Source page the link leads to, and its output page.
    pub source_target: usize,
    pub target: usize,
}

pub(crate) struct CatalogPlan<'a> {
    pub parts: Vec<PartSource<'a>>,
    /// `(part, source page)` of every output page, in output order.
    pub pages: Vec<(usize, usize)>,
    pub relinks: Vec<Relink>,
}

/// What [`finish`] could not keep.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Unkept {
    /// Relinks that failed; their annotations were removed.
    pub relinks: usize,
    /// One flag per [`COPIED_KEYS`] entry.
    pub keys: [bool; 3],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CatalogError {
    /// Part `n`'s layers cannot be kept exactly.
    Layers(usize),
    /// The PDFium save cannot be read or updated.
    Output,
}

impl CatalogPlan<'_> {
    /// Whether [`finish`] has anything to do.
    pub fn needed(&self) -> bool {
        !self.relinks.is_empty()
            || self.parts.iter().any(|part| {
                part.layered
                    || part.document.is_some_and(|document| {
                        document
                            .catalog()
                            .is_ok_and(|catalog| COPIED_KEYS.iter().any(|key| has(catalog, key)))
                    })
            })
    }
}

/// Apply `plan` to `bytes` (PDFium's save) as one incremental update.
pub(crate) fn finish(
    bytes: Vec<u8>,
    plan: &CatalogPlan<'_>,
) -> Result<(Vec<u8>, Unkept), CatalogError> {
    let prev = Document::load_mem(&bytes).map_err(|_| CatalogError::Output)?;
    let mut out = Out {
        inc: IncrementalDocument::create_from(bytes, prev),
    };
    let pages = out.page_ids();
    if pages.len() != plan.pages.len() {
        return Err(CatalogError::Output);
    }
    let catalog_id = out.catalog_id().ok_or(CatalogError::Output)?;
    let mut unkept = Unkept::default();
    let mut catalog_entries: Vec<(&[u8], Object)> = Vec::new();

    // Layers, per layered part.
    let mut layer_parts = Vec::new();
    for (part, source) in plan.parts.iter().enumerate() {
        if !source.layered {
            continue;
        }
        let document = source.document.ok_or(CatalogError::Layers(part))?;
        let copied = keep_layers(&mut out, document, part, plan, &pages)
            .ok_or(CatalogError::Layers(part))?;
        layer_parts.push((part, copied));
    }
    if !layer_parts.is_empty() {
        let mut allowed = HashSet::new();
        let mut properties = Vec::new();
        for (part, layers) in layer_parts {
            allowed.extend(layers.groups.iter().copied());
            properties.push((part, layers.properties));
        }
        let combined = if let [(_, dict)] = properties.as_slice() {
            dict.clone()
        } else {
            combine(&out, properties.iter().map(|(part, dict)| (*part, dict)))?
        };
        if let Some(part) = reaches_foreign_group(&out, &pages, &allowed, plan) {
            return Err(CatalogError::Layers(part));
        }
        catalog_entries.push((b"OCProperties", Object::Dictionary(combined)));
    }

    // Relinks.
    let mut source_pages: HashMap<usize, Vec<ObjectId>> = HashMap::new();
    for (index, relink) in plan.relinks.iter().enumerate() {
        let document = plan.parts.get(relink.part).and_then(|part| part.document);
        let kept = document.and_then(|document| {
            let pages_of = source_pages
                .entry(relink.part)
                .or_insert_with(|| document.get_pages().into_values().collect());
            let view = source_view(document, pages_of, relink)?;
            let mut dest = vec![Object::Reference(*pages.get(relink.target)?)];
            dest.extend(view);
            relink_annotation(&mut out, pages[relink.page], index, Some(dest))
        });
        if kept.is_none() {
            unkept.relinks += 1;
            relink_annotation(&mut out, pages[relink.page], index, None)
                .ok_or(CatalogError::Output)?;
        }
    }

    // /Lang, /ViewerPreferences, /OutputIntents.
    for (slot, key) in COPIED_KEYS.iter().enumerate() {
        match agreed_value(plan, key) {
            Agreed::Absent => {}
            Agreed::Disagree => unkept.keys[slot] = true,
            Agreed::Value(part, raw) => {
                let document = plan.parts[part].document.ok_or(CatalogError::Output)?;
                let mut copier = Copier::strict(document);
                match copier.copy(&mut out, raw, 0) {
                    Some(object) => catalog_entries.push((key, object)),
                    None => unkept.keys[slot] = true,
                }
            }
        }
    }

    if !catalog_entries.is_empty() {
        let catalog = out
            .get_mut(catalog_id)
            .and_then(|object| object.as_dict_mut().ok())
            .ok_or(CatalogError::Output)?;
        for (key, object) in catalog_entries {
            catalog.set(key.to_vec(), object);
        }
    }
    let mut bytes = Vec::new();
    out.inc
        .save_to(&mut bytes)
        .map_err(|_| CatalogError::Output)?;
    Ok((bytes, unkept))
}

/// The output: objects changed by this update, else PDFium's save.
struct Out {
    inc: IncrementalDocument,
}

impl Out {
    fn get(&self, id: ObjectId) -> Option<&Object> {
        self.inc
            .new_document
            .objects
            .get(&id)
            .or_else(|| self.inc.get_prev_documents().objects.get(&id))
    }

    fn resolve<'a>(&'a self, mut object: &'a Object) -> Option<&'a Object> {
        for _ in 0..32 {
            match object {
                Object::Reference(id) => object = self.get(*id)?,
                other => return Some(other),
            }
        }
        None
    }

    fn get_mut(&mut self, id: ObjectId) -> Option<&mut Object> {
        self.inc.opt_clone_object_to_new_document(id).ok()?;
        self.inc.new_document.objects.get_mut(&id)
    }

    fn add(&mut self, object: Object) -> ObjectId {
        self.inc.new_document.add_object(object)
    }

    fn reserve(&mut self) -> ObjectId {
        self.inc.new_document.new_object_id()
    }

    fn set(&mut self, id: ObjectId, object: Object) {
        self.inc.new_document.objects.insert(id, object);
    }

    fn page_ids(&self) -> Vec<ObjectId> {
        self.inc
            .get_prev_documents()
            .get_pages()
            .into_values()
            .collect()
    }

    fn catalog_id(&self) -> Option<ObjectId> {
        self.inc
            .get_prev_documents()
            .trailer
            .get(b"Root")
            .and_then(Object::as_reference)
            .ok()
    }

    /// Every object id in the output.
    fn ids(&self) -> Vec<ObjectId> {
        let mut ids: BTreeSet<ObjectId> = self
            .inc
            .get_prev_documents()
            .objects
            .keys()
            .copied()
            .collect();
        ids.extend(self.inc.new_document.objects.keys().copied());
        ids.into_iter().collect()
    }
}

fn has(dict: &Dictionary, key: &[u8]) -> bool {
    dict.iter().any(|(k, _)| decoded(k).as_slice() == key)
}

/// The raw (unresolved) value of `key`, matching escaped spellings.
fn raw<'d>(dict: &'d Dictionary, key: &[u8]) -> Option<&'d Object> {
    dict.iter()
        .find(|(k, _)| decoded(k).as_slice() == key)
        .map(|(_, v)| v)
}

fn type_of(object: &Object) -> Option<Vec<u8>> {
    let dict = match object {
        Object::Dictionary(dict) => dict,
        Object::Stream(stream) => &stream.dict,
        _ => return None,
    };
    raw(dict, b"Type")
        .and_then(|t| t.as_name().ok())
        .map(decoded)
}

fn is_type(object: &Object, name: &[u8]) -> bool {
    type_of(object).as_deref() == Some(name)
}

/// Deep copy of source objects into the output, memoized per source object.
struct Copier<'s> {
    source: &'s Document,
    memo: HashMap<ObjectId, ObjectId>,
    budget: usize,
    strict: bool,
}

impl<'s> Copier<'s> {
    fn new(source: &'s Document) -> Self {
        Self {
            source,
            memo: HashMap::new(),
            budget: COPY_BUDGET,
            strict: false,
        }
    }

    fn strict(source: &'s Document) -> Self {
        Self {
            strict: true,
            ..Self::new(source)
        }
    }

    fn copy(&mut self, out: &mut Out, object: &Object, depth: usize) -> Option<Object> {
        if depth > MAX_DEPTH {
            return None;
        }
        Some(match object {
            Object::Reference(id) => Object::Reference(self.copy_ref(out, *id, depth)?),
            Object::Array(items) => Object::Array(
                items
                    .iter()
                    .map(|item| self.copy(out, item, depth + 1))
                    .collect::<Option<_>>()?,
            ),
            Object::Dictionary(dict) => Object::Dictionary(self.copy_dict(out, dict, depth)?),
            Object::Stream(stream) => {
                let dict = self.copy_dict(out, &stream.dict, depth)?;
                let mut copy = Stream::new(dict, stream.content.clone());
                copy.allows_compression = false;
                Object::Stream(copy)
            }
            other => other.clone(),
        })
    }

    fn copy_dict(&mut self, out: &mut Out, dict: &Dictionary, depth: usize) -> Option<Dictionary> {
        // Catalog data never needs pages or the page tree; copying one would
        // drag the source document along. Strict copies also have no layer
        // remap, so they must never clone an optional content group or
        // membership dictionary into an orphaned object.
        let forbidden_type = value(self.source, dict, b"Type")
            .and_then(|t| t.as_name().ok())
            .is_some_and(|t| {
                let name = decoded(t);
                matches!(name.as_slice(), b"Page" | b"Pages" | b"Catalog")
                    || (self.strict && matches!(name.as_slice(), b"OCG" | b"OCMD"))
            });
        if forbidden_type || has(dict, b"Parent") {
            return None;
        }
        let mut copy = Dictionary::new();
        for (key, item) in dict.iter() {
            copy.set(key.clone(), self.copy(out, item, depth + 1)?);
        }
        Some(copy)
    }

    fn copy_ref(&mut self, out: &mut Out, id: ObjectId, depth: usize) -> Option<ObjectId> {
        if let Some(&mapped) = self.memo.get(&id) {
            return Some(mapped);
        }
        self.budget = self.budget.checked_sub(1)?;
        let new = out.reserve();
        self.memo.insert(id, new);
        // A dangling reference is null (ISO 32000-1, 7.3.10).
        let copied = match self.source.get_object(id) {
            Ok(object) => self.copy(out, object, depth + 1)?,
            Err(_) if !self.strict => Object::Null,
            Err(_) => return None,
        };
        out.set(new, copied);
        Some(new)
    }
}

/// The copied layers of one part.
struct Layers {
    /// Output ids of every optional content group of this part.
    groups: HashSet<ObjectId>,
    /// The copied `/OCProperties`.
    properties: Dictionary,
}

fn keep_layers(
    out: &mut Out,
    source: &Document,
    part: usize,
    plan: &CatalogPlan<'_>,
    pages: &[ObjectId],
) -> Option<Layers> {
    let catalog = source.catalog().ok()?;
    let oc_raw = raw(catalog, b"OCProperties")?;
    let oc = resolve(source, oc_raw)?.as_dict().ok()?;
    let source_pages: Vec<ObjectId> = source.get_pages().into_values().collect();
    let mine: Vec<(usize, ObjectId)> = plan
        .pages
        .iter()
        .enumerate()
        .filter(|(_, (p, _))| *p == part)
        .map(|(index, &(_, page))| Some((index, *source_pages.get(page)?)))
        .collect::<Option<_>>()?;

    // 1. Walk every imported page next to its source page.
    let mut walk = Walk::new(source);
    for &(index, source_page) in &mine {
        let source_dict = source.get_dictionary(source_page).ok()?;
        let out_dict = out.get(pages[index])?.as_dict().ok()?.clone();
        walk.page(out, source_dict, &out_dict);
        if !walk.ok {
            return None;
        }
    }

    // 2. Source groups: the `/OCGs` list plus any group the walk reached.
    let mut groups: BTreeSet<ObjectId> = value(source, oc, b"OCGs")?
        .as_array()
        .ok()?
        .iter()
        .map(|item| item.as_reference().ok())
        .collect::<Option<_>>()?;
    for id in walk.map.keys() {
        if source.get_object(*id).is_ok_and(|o| is_type(o, b"OCG")) {
            groups.insert(*id);
        }
    }

    // 3. One output object per source group; references to the copies
    // PDFium made per import chunk go to the first.
    let mut copier = Copier::new(source);
    let mut duplicates: HashMap<ObjectId, ObjectId> = HashMap::new();
    let mut claimed: HashMap<ObjectId, ObjectId> = HashMap::new();
    for &group in &groups {
        let Some(outs) = walk.map.get(&group) else {
            continue;
        };
        for &copy in outs {
            if !out.get(copy).is_some_and(|o| is_type(o, b"OCG")) {
                return None;
            }
            if claimed
                .insert(copy, group)
                .is_some_and(|other| other != group)
            {
                return None;
            }
        }
        let mut outs = outs.iter().copied();
        let canonical = outs.next()?;
        copier.memo.insert(group, canonical);
        duplicates.extend(outs.map(|copy| (copy, canonical)));
    }
    if !duplicates.is_empty() {
        for id in out.ids() {
            if out
                .get(id)
                .is_some_and(|object| refers_to(object, &duplicates, 0))
            {
                let object = out.get_mut(id)?;
                rename(object, &duplicates, 0);
            }
        }
    }

    // 4. Page /Properties from the source page.
    let mut rebuilt: HashMap<ObjectId, ObjectId> = HashMap::new();
    for &(index, source_page) in &mine {
        let source_dict = source.get_dictionary(source_page).ok()?;
        let Some(resources) = inherited(source, source_dict, b"Resources") else {
            continue;
        };
        let resources = resources.as_dict().ok()?;
        let Some(props) = raw(resources, b"Properties") else {
            continue;
        };
        let props_key = props.as_reference().ok();
        let copied = copier.copy(out, props, 0)?;
        let page_id = pages[index];
        match out.get(page_id)?.as_dict().ok()?.get(b"Resources").ok()? {
            Object::Reference(shared) => {
                let shared = *shared;
                // Resources shared by output pages must come from one source
                // dictionary of /Properties.
                if let Some(previous) = props_key {
                    if rebuilt
                        .insert(shared, previous)
                        .is_some_and(|p| p != previous)
                    {
                        return None;
                    }
                } else if rebuilt.contains_key(&shared) {
                    return None;
                }
                out.get_mut(shared)?
                    .as_dict_mut()
                    .ok()?
                    .set("Properties", copied);
            }
            Object::Dictionary(_) => {
                out.get_mut(page_id)?
                    .as_dict_mut()
                    .ok()?
                    .get_mut(b"Resources")
                    .ok()?
                    .as_dict_mut()
                    .ok()?
                    .set("Properties", copied);
            }
            _ => return None,
        }
    }

    // 5. /OCProperties, groups mapped through the same memo.
    let properties = match copier.copy(out, oc_raw, 0)? {
        Object::Dictionary(dict) => dict,
        Object::Reference(id) => out.get(id)?.as_dict().ok()?.clone(),
        _ => return None,
    };
    // Every output group: the canonical imports and the copies made here.
    let groups = copier
        .memo
        .iter()
        .filter(|(from, _)| source.get_object(**from).is_ok_and(|o| is_type(o, b"OCG")))
        .map(|(_, &to)| to)
        .collect();
    Some(Layers { groups, properties })
}

/// `key` on `page` or the nearest `/Parent` that has it.
fn inherited<'d>(document: &'d Document, page: &'d Dictionary, key: &[u8]) -> Option<&'d Object> {
    let mut node = page;
    for _ in 0..64 {
        if let Some(found) = value(document, node, key) {
            return Some(found);
        }
        node = resolve(document, node.get(b"Parent").ok()?)?
            .as_dict()
            .ok()?;
    }
    None
}

fn refers_to(object: &Object, ids: &HashMap<ObjectId, ObjectId>, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    match object {
        Object::Reference(id) => ids.contains_key(id),
        Object::Array(items) => items.iter().any(|item| refers_to(item, ids, depth + 1)),
        Object::Dictionary(dict) => dict.iter().any(|(_, item)| refers_to(item, ids, depth + 1)),
        Object::Stream(stream) => stream
            .dict
            .iter()
            .any(|(_, item)| refers_to(item, ids, depth + 1)),
        _ => false,
    }
}

fn rename(object: &mut Object, ids: &HashMap<ObjectId, ObjectId>, depth: usize) {
    if depth > MAX_DEPTH {
        return;
    }
    match object {
        Object::Reference(id) => {
            if let Some(&to) = ids.get(id) {
                *id = to;
            }
        }
        Object::Array(items) => items
            .iter_mut()
            .for_each(|item| rename(item, ids, depth + 1)),
        Object::Dictionary(dict) => dict
            .iter_mut()
            .for_each(|(_, item)| rename(item, ids, depth + 1)),
        Object::Stream(stream) => stream
            .dict
            .iter_mut()
            .for_each(|(_, item)| rename(item, ids, depth + 1)),
        _ => {}
    }
}

/// Pairs source objects with the objects PDFium imported for them.
struct Walk<'s> {
    source: &'s Document,
    seen: HashSet<(ObjectId, ObjectId)>,
    /// Source object → its output copies.
    map: HashMap<ObjectId, BTreeSet<ObjectId>>,
    ok: bool,
}

impl<'s> Walk<'s> {
    fn new(source: &'s Document) -> Self {
        Self {
            source,
            seen: HashSet::new(),
            map: HashMap::new(),
            ok: true,
        }
    }

    /// A source page against its imported page. `/Rotate` may differ;
    /// annotations (links are edited) and the page `/Properties` (rebuilt)
    /// are not walked.
    fn page(&mut self, out: &Out, source: &Dictionary, imported: &Dictionary) {
        for (key, item) in source.iter() {
            let key = decoded(key);
            if matches!(
                key.as_slice(),
                b"Parent" | b"Annots" | b"Resources" | b"Rotate"
            ) {
                continue;
            }
            if let Some(other) = raw(imported, &key) {
                self.object(out, item, other, 0);
            }
        }
        let resources = inherited(self.source, source, b"Resources").and_then(|r| r.as_dict().ok());
        let imported_resources = imported
            .get(b"Resources")
            .ok()
            .and_then(|r| out.resolve(r))
            .and_then(|r| r.as_dict().ok());
        match (resources, imported_resources) {
            (Some(resources), Some(imported_resources)) => {
                for (key, item) in resources.iter() {
                    let key = decoded(key);
                    if key.as_slice() == b"Properties" {
                        continue;
                    }
                    match raw(imported_resources, &key) {
                        Some(other) => self.object(out, item, other, 0),
                        None => self.ok = false,
                    }
                }
            }
            (None, _) => {}
            (Some(_), None) => self.ok = false,
        }
    }

    fn object(&mut self, out: &Out, source: &Object, imported: &Object, depth: usize) {
        if !self.ok {
            return;
        }
        if depth > MAX_DEPTH {
            self.ok = false;
            return;
        }
        let doc: &'s Document = self.source;
        let source_id = source.as_reference().ok();
        let imported_id = imported.as_reference().ok();
        if source_id.is_some() && imported_id.is_none() {
            self.ok = false;
            return;
        }
        let Some(source_object) = resolve(doc, source) else {
            self.ok = false;
            return;
        };
        let Some(imported_object) = (match imported_id {
            Some(id) => out.get(id),
            None => Some(imported),
        }) else {
            self.ok = false;
            return;
        };
        if let (Some(source_id), Some(imported_id)) = (source_id, imported_id) {
            if !self.seen.insert((source_id, imported_id)) {
                return;
            }
            self.map.entry(source_id).or_default().insert(imported_id);
        }
        if !shallow_same(source_object, imported_object) {
            self.ok = false;
            return;
        }
        let (source_dict, imported_dict, stream) = match (source_object, imported_object) {
            (Object::Dictionary(a), Object::Dictionary(b)) => (a, b, false),
            (Object::Stream(a), Object::Stream(b)) => (&a.dict, &b.dict, true),
            (Object::Array(a), Object::Array(b)) => {
                for (x, y) in a.iter().zip(b) {
                    self.object(out, x, y, depth + 1);
                }
                return;
            }
            _ => return,
        };
        for (key, item) in source_dict.iter() {
            let key = decoded(key);
            if !walk_key(&key, stream) {
                continue;
            }
            let Some(other) = raw(imported_dict, &key) else {
                self.ok = false;
                return;
            };
            self.object(out, item, other, depth + 1);
        }
    }
}

/// Stream encoding may change on save. Page-tree backlinks are outside the walk.
fn walk_key(key: &[u8], stream: bool) -> bool {
    key != b"Parent" && !(stream && matches!(key, b"Length" | b"Filter" | b"DecodeParms"))
}

/// Two objects agree: kind, keys, `/Type`, stream bytes and
/// direct values.
fn shallow_same(a: &Object, b: &Object) -> bool {
    let keys = |dict: &Dictionary, stream: bool| -> BTreeSet<Vec<u8>> {
        dict.iter()
            .map(|(k, _)| decoded(k))
            .filter(|k| walk_key(k, stream))
            .collect()
    };
    match (a, b) {
        (Object::Dictionary(x), Object::Dictionary(y)) => {
            keys(x, false) == keys(y, false) && type_of(a) == type_of(b)
        }
        (Object::Stream(x), Object::Stream(y)) => {
            // PDFium's save Flate-encodes unfiltered streams: compare the
            // decoded bytes when the encoding differs.
            keys(&x.dict, true) == keys(&y.dict, true)
                && type_of(a) == type_of(b)
                && ((x.content == y.content
                    && raw(&x.dict, b"Filter") == raw(&y.dict, b"Filter")
                    && raw(&x.dict, b"DecodeParms") == raw(&y.dict, b"DecodeParms"))
                    || {
                        let plain =
                            |s: &Stream| s.get_plain_content_with_limit(MAX_STREAM_BYTES).ok();
                        plain(x).is_some_and(|px| plain(y).is_some_and(|py| px == py))
                    })
        }
        (Object::Array(x), Object::Array(y)) => x.len() == y.len(),
        (Object::Reference(_), _) | (_, Object::Reference(_)) => false,
        (x, y) => x == y,
    }
}

/// The first part one of whose output pages can reach an optional content
/// group outside `allowed`, following everything but `/Parent`.
fn reaches_foreign_group(
    out: &Out,
    pages: &[ObjectId],
    allowed: &HashSet<ObjectId>,
    plan: &CatalogPlan<'_>,
) -> Option<usize> {
    let mut seen = HashSet::new();
    for (index, &page) in pages.iter().enumerate() {
        let mut stack = vec![page];
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            let Some(object) = out.get(id) else { continue };
            if is_type(object, b"OCG") && !allowed.contains(&id) {
                return Some(plan.pages[index].0);
            }
            collect_refs(object, &mut stack, 0);
        }
    }
    None
}

fn collect_refs(object: &Object, into: &mut Vec<ObjectId>, depth: usize) {
    if depth > MAX_DEPTH {
        return;
    }
    match object {
        Object::Reference(id) => into.push(*id),
        Object::Array(items) => items
            .iter()
            .for_each(|item| collect_refs(item, into, depth + 1)),
        Object::Dictionary(dict) => dict
            .iter()
            .filter(|(key, _)| decoded(key).as_slice() != b"Parent")
            .for_each(|(_, item)| collect_refs(item, into, depth + 1)),
        Object::Stream(stream) => stream
            .dict
            .iter()
            .filter(|(key, _)| decoded(key).as_slice() != b"Parent")
            .for_each(|(_, item)| collect_refs(item, into, depth + 1)),
        _ => {}
    }
}

/// The items of array entry `key` of a copied dictionary.
fn refs(out: &Out, dict: &Dictionary, key: &[u8]) -> Vec<Object> {
    match raw(dict, key).and_then(|item| out.resolve(item)) {
        Some(Object::Array(items)) => items.clone(),
        _ => Vec::new(),
    }
}

/// The default configurations of several parts as one: every part's
/// effective OFF groups stay OFF under `/BaseState /ON`; `/Order`,
/// `/RBGroups`, `/Locked` and `/AS` are concatenated. All parts must have
/// the same effective `/Intent`. Alternate `/Configs` are kept side by side.
/// Each part's `/OCProperties` is already copied into `out` (its groups are output ids).
fn combine<'a>(
    out: &Out,
    parts: impl Iterator<Item = (usize, &'a Dictionary)>,
) -> Result<Dictionary, CatalogError> {
    let mut groups = Vec::new();
    let mut off = Vec::new();
    let mut order = Vec::new();
    let mut rb_groups = Vec::new();
    let mut locked = Vec::new();
    let mut usage = Vec::new();
    let mut intents = None;
    let mut configs = Vec::new();
    for (part, properties) in parts {
        let error = CatalogError::Layers(part);
        let mine = refs(out, properties, b"OCGs");
        let config = match raw(properties, b"D") {
            Some(object) => out
                .resolve(object)
                .and_then(|o| o.as_dict().ok())
                .ok_or(error)?
                .clone(),
            None => Dictionary::new(),
        };
        let base = raw(&config, b"BaseState")
            .and_then(|b| out.resolve(b))
            .and_then(|b| b.as_name().ok())
            .map(decoded);
        let on = refs(out, &config, b"ON");
        let mut part_off = refs(out, &config, b"OFF");
        if base.as_deref() == Some(b"OFF") {
            part_off = mine.iter().filter(|g| !on.contains(g)).cloned().collect();
        }
        off.extend(part_off);
        groups.extend(mine);
        order.extend(refs(out, &config, b"Order"));
        rb_groups.extend(refs(out, &config, b"RBGroups"));
        locked.extend(refs(out, &config, b"Locked"));
        usage.extend(refs(out, &config, b"AS"));
        let part_intents = effective_intents(out, &config).ok_or(error)?;
        if intents
            .as_ref()
            .is_some_and(|expected| *expected != part_intents)
        {
            return Err(error);
        }
        intents = Some(part_intents);
        configs.extend(refs(out, properties, b"Configs"));
    }
    let mut config = Dictionary::new();
    config.set("BaseState", Object::Name(b"ON".to_vec()));
    let mut put = |key: &str, items: Vec<Object>| {
        if !items.is_empty() {
            config.set(key, Object::Array(items));
        }
    };
    put("OFF", off);
    put("Order", order);
    put("RBGroups", rb_groups);
    put("Locked", locked);
    put("AS", usage);
    if let Some(intents) = intents {
        config.set(
            "Intent",
            Object::Array(intents.into_iter().map(Object::Name).collect()),
        );
    }
    let mut combined = Dictionary::new();
    combined.set("OCGs", Object::Array(groups));
    combined.set("D", Object::Dictionary(config));
    if !configs.is_empty() {
        combined.set("Configs", Object::Array(configs));
    }
    Ok(combined)
}

/// The configuration's intent defaults to View (ISO 32000-1, Table 100).
fn effective_intents(out: &Out, config: &Dictionary) -> Option<BTreeSet<Vec<u8>>> {
    let intent = match raw(config, b"Intent") {
        Some(intent) => out.resolve(intent)?,
        None => &Object::Null,
    };
    match intent {
        Object::Null => Some(BTreeSet::from([b"View".to_vec()])),
        // lopdf already decodes name escapes. Preserve literal '#' bytes.
        Object::Name(name) => Some(BTreeSet::from([name.clone()])),
        Object::Array(names) => names
            .iter()
            .map(|item| Some(out.resolve(item)?.as_name().ok()?.to_vec()))
            .collect(),
        _ => None,
    }
}

/// Write `dest` on the tagged link (`None`: remove the link instead).
fn relink_annotation(
    out: &mut Out,
    page: ObjectId,
    tag: usize,
    dest: Option<Vec<Object>>,
) -> Option<()> {
    let page_dict = out.get(page)?.as_dict().ok()?;
    let annots_raw = page_dict.get(b"Annots").ok()?.clone();
    let annots = out.resolve(&annots_raw)?.as_array().ok()?.clone();
    let tag_value = tag.to_string().into_bytes();
    let position = annots.iter().position(|item| {
        out.resolve(item)
            .and_then(|annot| annot.as_dict().ok())
            .and_then(|annot| annot.get(RELINK_KEY.as_bytes()).ok())
            .and_then(|value| value.as_str().ok())
            .is_some_and(|value| value == tag_value.as_slice())
    })?;
    match dest {
        Some(dest) => {
            let id = annots[position].as_reference().ok()?;
            let annot = out.get_mut(id)?.as_dict_mut().ok()?;
            annot.remove(RELINK_KEY.as_bytes());
            annot.remove(b"A");
            annot.set("Dest", Object::Array(dest));
        }
        None => {
            let mut annots = annots;
            annots.remove(position);
            match annots_raw {
                Object::Reference(id) => *out.get_mut(id)? = Object::Array(annots),
                _ => out
                    .get_mut(page)?
                    .as_dict_mut()
                    .ok()?
                    .set("Annots", Object::Array(annots)),
            }
        }
    }
    Some(())
}

/// The view of the source link's destination (everything after its page),
/// if it leads to the expected page and holds only direct values.
fn source_view(source: &Document, pages: &[ObjectId], relink: &Relink) -> Option<Vec<Object>> {
    let page = source
        .get_dictionary(*pages.get(relink.source_page)?)
        .ok()?;
    let annots = value(source, page, b"Annots")?.as_array().ok()?;
    let annot = resolve(source, annots.get(relink.source_annot)?)?
        .as_dict()
        .ok()?;
    if value(source, annot, b"Subtype")?
        .as_name()
        .ok()
        .map(decoded)?
        != b"Link"
    {
        return None;
    }
    let dest = match value(source, annot, b"Dest") {
        Some(dest) => dest,
        None => {
            let action = value(source, annot, b"A")?.as_dict().ok()?;
            if value(source, action, b"S")?.as_name().ok().map(decoded)? != b"GoTo" {
                return None;
            }
            value(source, action, b"D")?
        }
    };
    let dest = explicit_dest(source, dest, 0)?;
    let (first, view) = dest.split_first()?;
    if pages
        .iter()
        .position(|&p| first.as_reference().ok() == Some(p))
        != Some(relink.source_target)
    {
        return None;
    }
    view.iter()
        .all(|item| {
            matches!(
                item,
                Object::Null
                    | Object::Integer(_)
                    | Object::Real(_)
                    | Object::Name(_)
                    | Object::Boolean(_)
            )
        })
        .then(|| view.to_vec())
}

/// An explicit destination array for `dest`, resolving named destinations
/// through the catalog `/Dests` dictionary or the `/Names` `/Dests` tree.
fn explicit_dest<'d>(
    source: &'d Document,
    dest: &'d Object,
    depth: usize,
) -> Option<&'d Vec<Object>> {
    if depth > 4 {
        return None;
    }
    match resolve(source, dest)? {
        Object::Array(items) => Some(items),
        Object::Dictionary(dict) => explicit_dest(source, value(source, dict, b"D")?, depth + 1),
        Object::Name(name) => {
            let catalog = source.catalog().ok()?;
            let dests = value(source, catalog, b"Dests")?.as_dict().ok()?;
            explicit_dest(source, dests.get(name).ok()?, depth + 1)
        }
        Object::String(name, _) => {
            let catalog = source.catalog().ok()?;
            let names = value(source, catalog, b"Names")?.as_dict().ok()?;
            let tree = value(source, names, b"Dests")?.as_dict().ok()?;
            explicit_dest(source, name_tree_lookup(source, tree, name, 0)?, depth + 1)
        }
        _ => None,
    }
}

fn name_tree_lookup<'d>(
    source: &'d Document,
    node: &'d Dictionary,
    key: &[u8],
    depth: usize,
) -> Option<&'d Object> {
    if depth > 32 {
        return None;
    }
    if let Some(names) = value(source, node, b"Names").and_then(|n| n.as_array().ok()) {
        for pair in names.chunks(2) {
            if let [name, item] = pair {
                if resolve(source, name).and_then(|n| n.as_str().ok()) == Some(key) {
                    return Some(item);
                }
            }
        }
    }
    let kids = value(source, node, b"Kids")?.as_array().ok()?;
    kids.iter().find_map(|kid| {
        let kid = resolve(source, kid)?.as_dict().ok()?;
        name_tree_lookup(source, kid, key, depth + 1)
    })
}

enum Agreed<'a> {
    Absent,
    Disagree,
    Value(usize, &'a Object),
}

/// The value of catalog `key` the output keeps: the only part's, or the
/// value every part has and agrees on.
fn agreed_value<'a>(plan: &'a CatalogPlan<'_>, key: &[u8]) -> Agreed<'a> {
    let mut found: Vec<Option<(usize, &'a Document, &'a Object)>> = Vec::new();
    for (part, source) in plan.parts.iter().enumerate() {
        let Some(document) = source.document else {
            // Unreadable here; the caller reports names it saw.
            found.push(None);
            continue;
        };
        let value = document
            .catalog()
            .ok()
            .and_then(|catalog| raw(catalog, key))
            .map(|object| (part, document, object));
        found.push(value);
    }
    if found.iter().all(Option::is_none) {
        return Agreed::Absent;
    }
    let Some(Some((part, first_doc, first))) = found.first().copied() else {
        return Agreed::Disagree;
    };
    for other in &found[1..] {
        match other {
            Some((_, doc, object)) if deep_eq(first_doc, first, doc, object, 0) => {}
            _ => return Agreed::Disagree,
        }
    }
    Agreed::Value(part, first)
}

/// Structural equality of two objects in (possibly) different documents.
fn deep_eq(da: &Document, a: &Object, db: &Document, b: &Object, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    let (Some(a), Some(b)) = (resolve(da, a), resolve(db, b)) else {
        return false;
    };
    let dicts = |x: &Dictionary, y: &Dictionary| {
        let keys = |d: &Dictionary| -> BTreeSet<Vec<u8>> {
            d.iter()
                .map(|(k, _)| decoded(k))
                .filter(|k| k.as_slice() != b"Length")
                .collect()
        };
        keys(x) == keys(y)
            && x.iter().all(|(k, v)| {
                decoded(k).as_slice() == b"Length"
                    || value_raw(y, k).is_some_and(|w| deep_eq(da, v, db, w, depth + 1))
            })
    };
    match (a, b) {
        (Object::Dictionary(x), Object::Dictionary(y)) => dicts(x, y),
        (Object::Stream(x), Object::Stream(y)) => x.content == y.content && dicts(&x.dict, &y.dict),
        (Object::Array(x), Object::Array(y)) => {
            x.len() == y.len()
                && x.iter()
                    .zip(y.iter())
                    .all(|(v, w)| deep_eq(da, v, db, w, depth + 1))
        }
        (x, y) => x == y,
    }
}

fn value_raw<'d>(dict: &'d Dictionary, key: &[u8]) -> Option<&'d Object> {
    let key = decoded(key);
    raw(dict, &key)
}
