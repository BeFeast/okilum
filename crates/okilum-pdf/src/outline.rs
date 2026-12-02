//! Document outline (bookmarks, `/Outlines`) read on the engine thread (#3430).

use crate::doc::PdfDocument;
use crate::engine::with_engine;
use pdfium_render::prelude::{PdfiumLibraryBindings, FPDF_BOOKMARK, FPDF_DEST, FPDF_DOCUMENT};
use std::collections::HashSet;

/// Entries read at most; a larger (or cyclic) outline is cut off there.
pub const MAX_OUTLINE_ENTRIES: usize = 10_000;
/// Nesting read at most; deeper entries are left out.
pub const MAX_OUTLINE_DEPTH: usize = 32;
const PDFACTION_GOTO: std::ffi::c_ulong = 1;

/// One outline entry in pre-order. Its descendants are `index + 1..subtree_end`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineEntry {
    pub title: String,
    /// Destination page, from an explicit or named destination or a `/GoTo`
    /// action; `None` for entries that go nowhere in this document.
    pub page: Option<usize>,
    pub depth: usize,
    pub subtree_end: usize,
    /// The document's own open state for an entry with children (positive `/Count`).
    pub open: bool,
}

impl PdfDocument {
    /// The flattened outline, empty when the document has none. Queued as a
    /// tool job, so visible page renders run first. Read-only.
    pub fn outline(&self) -> Vec<OutlineEntry> {
        let id = self.id;
        let pages = self.sizes.len();
        with_engine(move |engine| {
            let handle = engine.document_handle(id)?;
            Some(read_outline(engine.bindings(), handle, pages))
        })
        .ok()
        .flatten()
        .unwrap_or_default()
    }
}

fn read_outline(
    api: &dyn PdfiumLibraryBindings,
    doc: FPDF_DOCUMENT,
    pages: usize,
) -> Vec<OutlineEntry> {
    let mut entries: Vec<OutlineEntry> = Vec::new();
    let mut seen = HashSet::new();
    // Bookmarks still to read, with their depth.
    let mut stack: Vec<(FPDF_BOOKMARK, usize)> = Vec::new();
    let mut open_parents: Vec<usize> = Vec::new();
    let first = unsafe { api.FPDFBookmark_GetFirstChild(doc, std::ptr::null_mut()) };
    if !first.is_null() {
        stack.push((first, 0));
    }
    while let Some((bookmark, depth)) = stack.pop() {
        if entries.len() >= MAX_OUTLINE_ENTRIES || !seen.insert(bookmark as usize) {
            continue;
        }
        // Close every subtree this entry is not part of.
        while open_parents
            .last()
            .is_some_and(|&parent| entries[parent].depth >= depth)
        {
            let parent = open_parents.pop().unwrap();
            entries[parent].subtree_end = entries.len();
        }
        let index = entries.len();
        let child = if depth + 1 < MAX_OUTLINE_DEPTH {
            unsafe { api.FPDFBookmark_GetFirstChild(doc, bookmark) }
        } else {
            std::ptr::null_mut()
        };
        entries.push(OutlineEntry {
            title: title(api, bookmark),
            page: destination_page(api, doc, bookmark).filter(|&page| page < pages),
            depth,
            subtree_end: index + 1,
            open: unsafe { api.FPDFBookmark_GetCount(bookmark) } > 0,
        });
        open_parents.push(index);
        let next = unsafe { api.FPDFBookmark_GetNextSibling(doc, bookmark) };
        if !next.is_null() {
            stack.push((next, depth));
        }
        if !child.is_null() {
            stack.push((child, depth + 1));
        }
    }
    for parent in open_parents {
        entries[parent].subtree_end = entries.len();
    }
    entries
}

fn title(api: &dyn PdfiumLibraryBindings, bookmark: FPDF_BOOKMARK) -> String {
    let len = unsafe { api.FPDFBookmark_GetTitle(bookmark, std::ptr::null_mut(), 0) } as usize;
    if len < 2 {
        return String::new();
    }
    let mut buffer = vec![0u16; len.div_ceil(2)];
    let written = unsafe {
        api.FPDFBookmark_GetTitle(
            bookmark,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 2) as _,
        )
    } as usize;
    buffer.truncate(written.min(len) / 2);
    clean_title(&String::from_utf16_lossy(&buffer))
}

/// One display line: control characters (line breaks included) become spaces.
fn clean_title(raw: &str) -> String {
    raw.trim_end_matches('\0')
        .split(char::is_control)
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ")
}

fn destination_page(
    api: &dyn PdfiumLibraryBindings,
    doc: FPDF_DOCUMENT,
    bookmark: FPDF_BOOKMARK,
) -> Option<usize> {
    // PDFium resolves named destinations (/Dests and the /Names tree) here.
    let mut dest: FPDF_DEST = unsafe { api.FPDFBookmark_GetDest(doc, bookmark) };
    if dest.is_null() {
        let action = unsafe { api.FPDFBookmark_GetAction(bookmark) };
        if action.is_null() || unsafe { api.FPDFAction_GetType(action) } != PDFACTION_GOTO {
            return None;
        }
        dest = unsafe { api.FPDFAction_GetDest(doc, action) };
        if dest.is_null() {
            return None;
        }
    }
    usize::try_from(unsafe { api.FPDFDest_GetDestPageIndex(doc, dest) }).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{dictionary, Document, Object, ObjectId, StringFormat};

    fn pages(doc: &Document) -> Vec<ObjectId> {
        doc.get_pages().into_values().collect()
    }

    fn dest(page: ObjectId) -> Object {
        Object::Array(vec![Object::Reference(page), Object::Name(b"Fit".to_vec())])
    }

    fn text(value: &str) -> Object {
        Object::String(value.as_bytes().to_vec(), StringFormat::Literal)
    }

    /// Links `items` as siblings under `parent` and returns their ids.
    fn link(doc: &mut Document, parent: ObjectId, items: Vec<lopdf::Dictionary>) -> Vec<ObjectId> {
        let ids: Vec<_> = items
            .into_iter()
            .map(|mut item| {
                item.set("Parent", parent);
                doc.add_object(item)
            })
            .collect();
        for pair in ids.windows(2) {
            doc.get_dictionary_mut(pair[0])
                .unwrap()
                .set("Next", pair[1]);
            doc.get_dictionary_mut(pair[1])
                .unwrap()
                .set("Prev", pair[0]);
        }
        let parent = doc.get_dictionary_mut(parent).unwrap();
        parent.set("First", ids[0]);
        parent.set("Last", *ids.last().unwrap());
        ids
    }

    fn book() -> Vec<u8> {
        let colors = [(200., 200., [1., 0., 0.]); 4];
        let mut doc = Document::load_mem(&crate::fixture::pdf(&colors)).unwrap();
        let page = pages(&doc);
        let root = doc.add_object(dictionary! { "Type" => "Outlines" });
        let top = link(
            &mut doc,
            root,
            vec![
                dictionary! { "Title" => text("Preface"), "Dest" => dest(page[0]) },
                dictionary! { "Title" => text("Part\r\nOne"), "Dest" => dest(page[1]), "Count" => -2 },
                dictionary! { "Title" => text("Elsewhere"), "A" => dictionary! {
                    "S" => "URI", "URI" => text("https://example.invalid/"),
                } },
                dictionary! { "Title" => text("Open part"), "Dest" => dest(page[3]), "Count" => 1 },
            ],
        );
        link(
            &mut doc,
            top[1],
            vec![
                dictionary! { "Title" => text("Alpha"), "A" => dictionary! {
                    "S" => "GoTo", "D" => dest(page[1]),
                } },
                dictionary! { "Title" => text("Bravo"), "Dest" => text("bravo") },
            ],
        );
        link(
            &mut doc,
            top[3],
            vec![dictionary! { "Title" => text("Deep"), "Dest" => dest(page[3]) }],
        );
        let names = vec![text("bravo"), dest(page[2])];
        let catalog = doc.catalog_mut().unwrap();
        catalog.set("Outlines", root);
        catalog.set(
            "Names",
            dictionary! { "Dests" => dictionary! { "Names" => names } },
        );
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    fn entry(
        title: &str,
        page: Option<usize>,
        depth: usize,
        end: usize,
        open: bool,
    ) -> OutlineEntry {
        OutlineEntry {
            title: title.into(),
            page,
            depth,
            subtree_end: end,
            open,
        }
    }

    #[test]
    fn reads_two_levels_with_explicit_named_and_goto_destinations() {
        let doc = PdfDocument::open(book(), None).unwrap();
        assert_eq!(
            doc.outline(),
            [
                entry("Preface", Some(0), 0, 1, false),
                entry("Part One", Some(1), 0, 4, false),
                entry("Alpha", Some(1), 1, 3, false),
                entry("Bravo", Some(2), 1, 4, false),
                entry("Elsewhere", None, 0, 5, false),
                entry("Open part", Some(3), 0, 7, true),
                entry("Deep", Some(3), 1, 7, false),
            ]
        );
    }

    #[test]
    fn a_document_without_outline_has_no_entries() {
        let doc =
            PdfDocument::open(crate::fixture::pdf(&[(200., 200., [1., 0., 0.])]), None).unwrap();
        assert!(doc.outline().is_empty());
    }

    #[test]
    fn a_cyclic_outline_ends() {
        let mut doc = Document::load_mem(&book()).unwrap();
        // Make "Deep" point back at its own parent as next sibling.
        let ids: Vec<ObjectId> = doc
            .objects
            .iter()
            .filter(|(_, o)| {
                o.as_dict()
                    .ok()
                    .and_then(|d| d.get(b"Title").ok())
                    .and_then(|t| t.as_str().ok())
                    .is_some_and(|t| t == b"Deep" || t == b"Open part")
            })
            .map(|(id, _)| *id)
            .collect();
        let (deep, open) = {
            let title = |id: &ObjectId| {
                doc.get_dictionary(*id)
                    .unwrap()
                    .get(b"Title")
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_vec()
            };
            if title(&ids[0]) == b"Deep" {
                (ids[0], ids[1])
            } else {
                (ids[1], ids[0])
            }
        };
        doc.get_dictionary_mut(deep).unwrap().set("Next", open);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let outline = PdfDocument::open(bytes, None).unwrap().outline();
        assert!(outline.len() < MAX_OUTLINE_ENTRIES, "{}", outline.len());
        assert_eq!(outline[0].title, "Preface");
    }

    #[test]
    fn six_hundred_page_book_outline_reads_quickly() {
        let colors = vec![(200., 200., [1., 1., 1.]); 600];
        let mut doc = Document::load_mem(&crate::fixture::pdf(&colors)).unwrap();
        let page = pages(&doc);
        let root = doc.add_object(dictionary! { "Type" => "Outlines" });
        let parts = link(
            &mut doc,
            root,
            (0..30)
                .map(|p| dictionary! { "Title" => text(&format!("Part {p}")), "Dest" => dest(page[p * 20]), "Count" => -20 })
                .collect(),
        );
        for (p, part) in parts.iter().enumerate() {
            link(
                &mut doc,
                *part,
                (0..20)
                    .map(|c| dictionary! { "Title" => text(&format!("Section {p}.{c}")), "Dest" => dest(page[p * 20 + c]) })
                    .collect(),
            );
        }
        doc.catalog_mut().unwrap().set("Outlines", root);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let doc = PdfDocument::open(bytes, None).unwrap();
        let started = std::time::Instant::now();
        let outline = doc.outline();
        let elapsed = started.elapsed();
        eprintln!("outline of 630 entries over 600 pages: {elapsed:?}");
        assert_eq!(outline.len(), 630);
        assert_eq!(outline[629].page, Some(599));
        assert_eq!(outline[21].title, "Part 1");
        assert_eq!(outline[21].subtree_end, 42);
        assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
    }

    #[test]
    fn titles_become_one_line() {
        assert_eq!(clean_title("  A\nB\tC\0"), "A B C");
    }
}
