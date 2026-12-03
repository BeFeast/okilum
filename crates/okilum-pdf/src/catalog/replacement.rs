//! Single-source catalog data whose page references have to follow Replace.

use super::{deep_eq, explicit_dest, raw, Copier, Out, MAX_DEPTH};
use crate::signatures::{decoded, resolve, value};
use lopdf::{Dictionary, Document, IncrementalDocument, Object, ObjectId};
use std::collections::{HashMap, HashSet};

/// Entries handled here after the regular page-operation catalog pass.
pub(crate) const KEPT_KEYS: [&[u8]; 5] = [b"Version", b"Metadata", b"Names", b"Dests", b"Outlines"];

/// Restore catalog data specific to a single source. Failure identifies the
/// catalog entry that could not be restored, before any file is staged.
pub(crate) fn finish(
    source: &Document,
    bytes: Vec<u8>,
    order: &[usize],
) -> Result<Vec<u8>, &'static [u8]> {
    let catalog = source.catalog().map_err(|_| b"Root".as_slice())?;
    if !KEPT_KEYS.iter().any(|key| catalog.has(key)) {
        return Ok(bytes);
    }
    let previous = Document::load_mem(&bytes).map_err(|_| b"Root".as_slice())?;
    let mut out = Out {
        inc: IncrementalDocument::create_from(bytes, previous),
    };
    let pages = out.page_ids();
    let source_pages: Vec<_> = source.get_pages().into_values().collect();
    if pages.len() != order.len() {
        return Err(b"Pages");
    }
    let mut page_map = HashMap::from_iter(source_pages.iter().map(|&id| (id, None)));
    for (&index, page) in order.iter().zip(pages) {
        let source_page = source_pages.get(index).ok_or(b"Pages".as_slice())?;
        page_map.insert(*source_page, Some(page));
    }
    let mut copy = Navigation {
        source,
        pages: page_map,
        copier: Copier::strict(source),
        seen: HashSet::new(),
    };
    let catalog_id = out.catalog_id().ok_or(b"Root".as_slice())?;
    for key in KEPT_KEYS {
        let Ok(raw) = catalog.get(key) else { continue };
        let object = match key {
            b"Names" => copy.names(&mut out, raw),
            b"Dests" => copy.legacy_dests(&mut out, raw),
            b"Outlines" => copy.outline_root(&mut out, raw),
            b"Metadata" if !matches!(resolve(source, raw), Some(Object::Stream(_))) => None,
            b"Version" if !matches!(resolve(source, raw), Some(Object::Name(_))) => None,
            _ => copy.copier.copy(&mut out, raw, 0),
        }
        .ok_or(key)?;
        out.get_mut(catalog_id)
            .and_then(|o| o.as_dict_mut().ok())
            .ok_or(b"Root".as_slice())?
            .set(key.to_vec(), object);
    }
    let mut result = Vec::new();
    out.inc
        .save_to(&mut result)
        .map_err(|_| b"Root".as_slice())?;
    Ok(result)
}

struct Navigation<'s> {
    source: &'s Document,
    /// Includes removed pages with a value of None. Unknown pages are errors.
    pages: HashMap<ObjectId, Option<ObjectId>>,
    copier: Copier<'s>,
    seen: HashSet<ObjectId>,
}

impl Navigation<'_> {
    /// Outer None means unreadable. Inner None means a known, removed target.
    fn target(&self, raw: &Object) -> Option<Option<ObjectId>> {
        let dest = explicit_dest(self.source, raw, 0)?;
        self.pages.get(&dest.first()?.as_reference().ok()?).copied()
    }

    /// Copy a destination definition, retaining an optional dictionary wrapper.
    /// The definition itself must be explicit.
    fn destination(&mut self, out: &mut Out, raw: &Object) -> Option<Option<Object>> {
        let object = resolve(self.source, raw)?;
        let (items, wrapper) = match object {
            Object::Array(items) => (items, None),
            Object::Dictionary(dict) => (
                resolve(self.source, dict.get(b"D").ok()?)?
                    .as_array()
                    .ok()?,
                Some(dict),
            ),
            _ => return None,
        };
        let (first, view) = items.split_first()?;
        let page = self.pages.get(&first.as_reference().ok()?)?;
        let Some(page) = page else {
            // A removed destination has no place for extension data.
            return wrapper.is_none_or(|dict| dict.len() == 1).then_some(None);
        };
        let mut remapped = vec![Object::Reference(*page)];
        for item in view {
            remapped.push(self.copier.copy(out, item, 0)?);
        }
        let dest = Object::Array(remapped);
        let object = if let Some(dict) = wrapper {
            let mut copy = Dictionary::new();
            for (key, value) in dict.iter().filter(|(key, _)| key.as_slice() != b"D") {
                copy.set(key.clone(), self.copier.copy(out, value, 0)?);
            }
            copy.set("D", dest);
            Object::Dictionary(copy)
        } else {
            dest
        };
        Some(Some(object))
    }

    fn legacy_dests(&mut self, out: &mut Out, raw: &Object) -> Option<Object> {
        let dict = resolve(self.source, raw)?.as_dict().ok()?;
        let mut copy = Dictionary::new();
        for (key, raw) in dict.iter() {
            if let Some(dest) = self.destination(out, raw)? {
                copy.set(key.clone(), dest);
            }
        }
        Some(Object::Dictionary(copy))
    }

    fn names(&mut self, out: &mut Out, raw: &Object) -> Option<Object> {
        let dict = resolve(self.source, raw)?.as_dict().ok()?;
        let mut copy = Dictionary::new();
        for (key, raw) in dict.iter() {
            let object = match key.as_slice() {
                b"EmbeddedFiles" => {
                    resolve(self.source, raw)?.as_dict().ok()?;
                    self.copier.copy(out, raw, 0)?
                }
                b"Dests" => self.name_tree(out, raw, 0)?.map_or_else(
                    || Object::Dictionary(lopdf::dictionary! { "Names" => Vec::<Object>::new() }),
                    |(tree, _)| Object::Dictionary(tree),
                ),
                _ => return None,
            };
            copy.set(key.clone(), object);
        }
        Some(Object::Dictionary(copy))
    }

    /// Copy a destination name tree and prune empty branches after deletion.
    fn name_tree(
        &mut self,
        out: &mut Out,
        raw: &Object,
        depth: usize,
    ) -> Option<Option<(Dictionary, [Object; 2])>> {
        self.visit(raw, depth)?;
        let node = resolve(self.source, raw)?.as_dict().ok()?;
        if node
            .iter()
            .any(|(k, _)| !matches!(k.as_slice(), b"Names" | b"Kids" | b"Limits"))
        {
            return None;
        }
        let mut result = Dictionary::new();
        let mut limits = None;
        match (node.get(b"Names"), node.get(b"Kids")) {
            (Ok(names), Err(_)) => {
                let names = resolve(self.source, names)?.as_array().ok()?;
                let mut entries = Vec::new();
                for pair in names.chunks(2) {
                    let [name, dest] = pair else { return None };
                    let name = resolve(self.source, name)?;
                    if let Some(dest) = self.destination(out, dest)? {
                        extend_limits(&mut limits, name, name)?;
                        entries.extend([name.clone(), dest]);
                    } else {
                        name.as_str().ok()?;
                    }
                }
                result.set("Names", entries);
            }
            (Err(_), Ok(kids)) => {
                let kids = resolve(self.source, kids)?.as_array().ok()?;
                let mut children = Vec::new();
                for child in kids {
                    if let Some((node, [first, last])) = self.name_tree(out, child, depth + 1)? {
                        extend_limits(&mut limits, &first, &last)?;
                        children.push(Object::Reference(out.add(Object::Dictionary(node))));
                    }
                }
                result.set("Kids", children);
            }
            _ => return None,
        }
        let Some(limits) = limits else {
            return Some(None);
        };
        if depth > 0 || node.has(b"Limits") {
            result.set("Limits", limits.to_vec());
        }
        Some(Some((result, limits)))
    }

    fn visit(&mut self, raw: &Object, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        if let Object::Reference(id) = raw {
            if self.seen.len() >= super::COPY_BUDGET || !self.seen.insert(*id) {
                return None;
            }
        }
        Some(())
    }

    fn outline_root(&mut self, out: &mut Out, raw: &Object) -> Option<Object> {
        let root = resolve(self.source, raw)?.as_dict().ok()?;
        let id = out.reserve();
        let mut copy = self.outline_fields(out, root, &[b"First", b"Last"])?;
        self.outline_children(out, root, &mut copy, raw.as_reference().ok(), id, 0)?;
        out.set(id, Object::Dictionary(copy));
        Some(Object::Reference(id))
    }

    fn outline_children(
        &mut self,
        out: &mut Out,
        source: &Dictionary,
        copy: &mut Dictionary,
        source_parent: Option<ObjectId>,
        parent: ObjectId,
        depth: usize,
    ) -> Option<()> {
        let (mut item, last) = match (source.get(b"First"), source.get(b"Last")) {
            (Ok(first), Ok(last)) => (first, last.as_reference().ok()?),
            (Err(_), Err(_)) => return Some(()),
            _ => return None,
        };
        let mut next_id = out.reserve();
        copy.set("First", next_id);
        let mut previous = None;
        let mut old_previous = None;
        loop {
            self.visit(item, depth)?;
            let old_id = item.as_reference().ok()?;
            let node = resolve(self.source, item)?.as_dict().ok()?;
            let old_parent = node.get(b"Parent").ok()?.as_reference().ok()?;
            let prev = node
                .get(b"Prev")
                .map(Object::as_reference)
                .ok()
                .transpose()
                .ok()?;
            if Some(old_parent) != source_parent || prev != old_previous {
                return None;
            }
            let id = next_id;
            let mut new = self.outline_fields(
                out,
                node,
                &[
                    b"Parent", b"Prev", b"Next", b"First", b"Last", b"Dest", b"A",
                ],
            )?;
            new.set("Parent", parent);
            if let Some(prev) = previous {
                new.set("Prev", prev);
            }
            self.outline_destination(out, node, &mut new)?;
            self.outline_children(out, node, &mut new, Some(old_id), id, depth + 1)?;
            if let Ok(next) = node.get(b"Next") {
                if old_id == last {
                    return None;
                }
                next_id = out.reserve();
                new.set("Next", next_id);
                out.set(id, Object::Dictionary(new));
                previous = Some(id);
                old_previous = Some(old_id);
                item = next;
            } else {
                if old_id != last {
                    return None;
                }
                out.set(id, Object::Dictionary(new));
                copy.set("Last", id);
                return Some(());
            }
        }
    }

    fn outline_fields(
        &mut self,
        out: &mut Out,
        source: &Dictionary,
        skipped: &[&[u8]],
    ) -> Option<Dictionary> {
        let mut result = Dictionary::new();
        for (key, value) in source
            .iter()
            .filter(|(key, _)| !skipped.contains(&key.as_slice()))
        {
            result.set(key.clone(), self.copier.copy(out, value, 0)?);
        }
        Some(result)
    }

    fn outline_destination(
        &mut self,
        out: &mut Out,
        source: &Dictionary,
        copy: &mut Dictionary,
    ) -> Option<()> {
        let (raw, action) = match (source.get(b"Dest"), source.get(b"A")) {
            (Ok(dest), Err(_)) => (dest, None),
            (Err(_), Ok(action_raw)) => {
                let action = resolve(self.source, action_raw)?.as_dict().ok()?;
                if !local_action(self.source, action_raw)? {
                    copy.set("A", self.copier.copy(out, action_raw, 0)?);
                    return Some(());
                }
                (raw(action, b"D")?, Some(action))
            }
            (Err(_), Err(_)) => return Some(()),
            _ => return None,
        };
        if self.target(raw)?.is_none() {
            // Leave the outline title, children and sibling links in place.
            return Some(());
        }
        let dest = match resolve(self.source, raw)? {
            Object::Name(_) | Object::String(_, _) => self.copier.copy(out, raw, 0)?,
            Object::Array(_) => self.destination(out, raw)??,
            _ => return None,
        };
        if let Some(action) = action {
            let mut mapped = self.outline_fields(out, action, &[b"D"])?;
            mapped.set("D", dest);
            copy.set("A", mapped);
        } else {
            copy.set("Dest", dest);
        }
        Some(())
    }
}

fn extend_limits(limits: &mut Option<[Object; 2]>, first: &Object, last: &Object) -> Option<()> {
    let first_key = first.as_str().ok()?;
    let last_key = last.as_str().ok()?;
    if first_key > last_key {
        return None;
    }
    if let Some([_, previous]) = limits {
        if previous.as_str().ok()? >= first_key {
            return None;
        }
        *previous = last.clone();
    } else {
        *limits = Some([first.clone(), last.clone()]);
    }
    Some(())
}

/// Action subtypes that do not reference local pages, optional content groups,
/// annotations or scripts, and therefore survive page operations unchanged.
const STATELESS_ACTION_SUBTYPES: [&[u8]; 4] = [b"URI", b"GoToR", b"Launch", b"Named"];

/// Classify an outline or link action:
/// - `Some(true)`: a simple local `/GoTo` action (no `/Next`) whose `/D` must be remapped;
/// - `Some(false)`: an allowlisted stateless/external action (including any `/Next` chain);
/// - `None`: any other action (such as `/SetOCGState`, `/GoToE`, `/Hide`, `/Rendition`,
///   `/GoTo3DView`, `/JavaScript`, or an invalid/cyclic `/Next` chain), which refuses Replace.
fn local_action(doc: &Document, raw_action: &Object) -> Option<bool> {
    let mut seen = HashSet::new();
    let action = resolve_unseen(doc, raw_action, &mut seen)?.as_dict().ok()?;
    let subtype = decoded(value(doc, action, b"S")?.as_name().ok()?);
    if subtype.as_slice() == b"GoTo" {
        return action
            .iter()
            .all(|(key, _)| matches!(decoded(key).as_slice(), b"Type" | b"S" | b"D"))
            .then_some(true);
    }
    stateless_action(doc, action, 0, &mut seen).map(|()| false)
}

fn stateless_action(
    doc: &Document,
    action: &Dictionary,
    depth: usize,
    seen: &mut HashSet<ObjectId>,
) -> Option<()> {
    if depth > MAX_DEPTH {
        return None;
    }
    let subtype = decoded(value(doc, action, b"S")?.as_name().ok()?);
    if !STATELESS_ACTION_SUBTYPES.contains(&subtype.as_slice()) {
        return None;
    }
    if let Some(next) = raw(action, b"Next") {
        match resolve_unseen(doc, next, seen)? {
            Object::Dictionary(dict) => stateless_action(doc, dict, depth + 1, seen)?,
            Object::Array(items) => {
                for item in items {
                    let dict = resolve_unseen(doc, item, seen)?.as_dict().ok()?;
                    stateless_action(doc, dict, depth + 1, seen)?;
                }
            }
            _ => return None,
        }
    }
    Some(())
}

fn resolve_unseen<'d>(
    doc: &'d Document,
    mut object: &'d Object,
    seen: &mut HashSet<ObjectId>,
) -> Option<&'d Object> {
    for _ in 0..32 {
        match object {
            Object::Reference(id) => {
                if seen.len() >= super::COPY_BUDGET || !seen.insert(*id) {
                    return None;
                }
                object = doc.get_object(*id).ok()?;
            }
            other => return Some(other),
        }
    }
    None
}

/// Check independently that each retained page has the same local link
/// destinations and views after applying the page map. This also catches a
/// PDFium link with an unresolved destination or a misidentified annotation.
pub(crate) fn check_links(
    source: &Document,
    result: &Document,
    order: &[usize],
    dropped: usize,
) -> Result<(), String> {
    let before: Vec<_> = source.get_pages().into_values().collect();
    let after: Vec<_> = result.get_pages().into_values().collect();
    if order.len() != after.len() {
        return Err("catalog navigation page count changed".into());
    }
    let mut targets = HashMap::from_iter(before.iter().map(|&id| (id, None)));
    for (&index, &id) in order.iter().zip(&after) {
        let old_id = before.get(index).ok_or("invalid source page map")?;
        targets.insert(*old_id, Some(id));
    }
    let output_targets = after.iter().map(|&id| (id, Some(id))).collect();
    let mut removed = 0;
    for (&index, &id) in order.iter().zip(&after) {
        let expected = local_links(source, before[index], &targets, &mut removed)
            .ok_or_else(|| format!("cannot check links on source page {}", index + 1))?;
        let mut missing_in_output = 0;
        let actual = local_links(result, id, &output_targets, &mut missing_in_output)
            .ok_or_else(|| format!("cannot check remapped links from source page {}", index + 1))?;
        let equal = expected.len() == actual.len()
            && expected.iter().zip(&actual).all(|(before, after)| {
                deep_eq(source, before.rect, result, after.rect, 0)
                    && match (&before.target, &after.target) {
                        (LinkTarget::Local(before), LinkTarget::Local(after)) => before == after,
                        (LinkTarget::Action(before), LinkTarget::Action(after)) => {
                            deep_eq(source, before, result, after, 0)
                        }
                        (LinkTarget::Inert, LinkTarget::Inert) => true,
                        _ => false,
                    }
            });
        if !equal {
            return Err(format!(
                "link destinations changed on source page {}",
                index + 1
            ));
        }
    }
    if removed != dropped {
        return Err("lost link count disagrees with deleted destinations".into());
    }
    Ok(())
}

struct Link<'d> {
    rect: &'d Object,
    target: LinkTarget<'d>,
}

enum LinkTarget<'d> {
    Local(Vec<Object>),
    Action(&'d Object),
    Inert,
}

fn local_links<'d>(
    doc: &'d Document,
    id: ObjectId,
    targets: &HashMap<ObjectId, Option<ObjectId>>,
    removed: &mut usize,
) -> Option<Vec<Link<'d>>> {
    let page = doc.get_dictionary(id).ok()?;
    let Ok(annots) = page.get(b"Annots") else {
        return Some(Vec::new());
    };
    let annots = resolve(doc, annots)?.as_array().ok()?;
    let mut links = Vec::new();
    for raw in annots {
        let annot = resolve(doc, raw)?.as_dict().ok()?;
        let subtype = resolve(doc, annot.get(b"Subtype").ok()?)?.as_name().ok()?;
        if subtype != b"Link" {
            continue;
        }
        if annot.has(b"AA") {
            return None;
        }
        let rect = annot.get(b"Rect").ok()?;
        let dest = match (annot.get(b"Dest"), annot.get(b"A")) {
            (Ok(dest), Err(_)) => dest,
            (Err(_), Ok(action_raw)) => {
                let action = resolve(doc, action_raw)?.as_dict().ok()?;
                if !local_action(doc, action_raw)? {
                    links.push(Link {
                        rect,
                        target: LinkTarget::Action(action_raw),
                    });
                    continue;
                }
                super::raw(action, b"D")?
            }
            (Err(_), Err(_)) => {
                links.push(Link {
                    rect,
                    target: LinkTarget::Inert,
                });
                continue;
            }
            _ => return None,
        };
        let (page, view) = explicit_dest(doc, dest, 0)?.split_first()?;
        if let Some(target) = targets.get(&page.as_reference().ok()?)? {
            let mut mapped = vec![Object::Reference(*target)];
            for value in view {
                let value = resolve(doc, value)?;
                match value {
                    Object::Null | Object::Integer(_) | Object::Real(_) | Object::Name(_) => {
                        mapped.push(value.clone());
                    }
                    _ => return None,
                }
            }
            links.push(Link {
                rect,
                target: LinkTarget::Local(mapped),
            });
        } else {
            *removed += 1;
        }
    }
    Some(links)
}
