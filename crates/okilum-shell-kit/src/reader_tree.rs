//! Derived, per-Reader folder browsing. No filesystem I/O or document bodies.
use okilum_core::vault::{EntryKind, VaultEntry};
use okilum_core::vault_descriptor::{NestedBoundaries, NestedBoundary};
use std::collections::HashMap;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct Row {
    pub path: String,
    pub label: String,
    pub kind: EntryKind,
    pub depth: usize,
    pub expanded: bool,
    /// Inside an Archive folder: rendered muted (docs/design/reader.md, #369).
    pub archived: bool,
    /// A `@`/`.` item shown only because hidden files are on or because it
    /// leads to the current note (#395): rendered muted with a marker.
    pub hidden: bool,
    /// The folder's index note (`@index.md`, #1512): listed first in its
    /// folder, muted, with its own icon, and shown without Show hidden
    /// files. Otherwise an ordinary note row.
    pub index: bool,
    /// Exact direct-child rules identity, independent of row visibility.
    pub agent_rules: Option<String>,
    pub agent_shim: bool,
    pub nested_boundary: Option<NestedBoundary>,
}

/// Built with the virtual list's rows, not while handling individual pixels.
pub struct Ancestors {
    rows: Vec<Option<Row>>,
    folders: HashMap<String, (usize, Row)>,
    roots: Vec<(usize, Row)>,
}
impl Ancestors {
    pub fn new(rows: Vec<Option<Row>>) -> Self {
        let folders = rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                row.as_ref()
                    .filter(|row| row.kind == EntryKind::Directory)
                    .map(|row| (row.path.clone(), (index, row.clone())))
            })
            .collect();
        let roots = rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                row.as_ref()
                    .filter(|row| row.kind == EntryKind::Directory && !row.path.contains('/'))
                    .map(|row| (index, row.clone()))
            })
            .collect();
        Self {
            rows,
            folders,
            roots,
        }
    }

    fn earlier_roots(&self, first: usize) -> Vec<Row> {
        let Some(current) = self.rows.iter().skip(first).find_map(Option::as_ref) else {
            return vec![];
        };
        let current_root = current.path.split('/').next().unwrap_or("");
        let end = self.roots.partition_point(|(index, _)| *index < first);
        self.roots[..end]
            .iter()
            .filter(|(_, row)| row.path != current_root)
            .map(|(_, row)| row.clone())
            .collect()
    }

    pub fn context(&self, first: usize) -> (Vec<Row>, Vec<Row>) {
        let earlier = self.earlier_roots(first);
        let mut ancestors = self.at(first);
        // Keep the root's name when the count overlays that root-folder row.
        if ancestors.is_empty() && !earlier.is_empty() {
            if let Some(row) = self
                .rows
                .iter()
                .skip(first)
                .find_map(Option::as_ref)
                .filter(|row| row.kind == EntryKind::Directory)
            {
                ancestors.push(row.clone());
            }
        }
        (ancestors, earlier)
    }

    fn at(&self, first: usize) -> Vec<Row> {
        if first == 0 {
            return vec![];
        }
        let Some(current) = self.rows.iter().skip(first).find_map(Option::as_ref) else {
            return vec![];
        };
        let mut result = Vec::new();
        let mut path = current.path.as_str();
        while let Some((parent, _)) = path.rsplit_once('/') {
            if let Some((index, row)) = self.folders.get(parent) {
                if *index < first {
                    result.push(row.clone());
                }
            }
            path = parent;
        }
        result.reverse();
        result
    }
}

/// Ancestors already scrolled out above the first visible row. Paths retain
/// vault identity; a similarly named sibling can never become a sticky parent.
#[cfg(test)]
fn sticky_ancestors(rows: &[Option<Row>], first: usize) -> Vec<Row> {
    Ancestors::new(rows.to_vec()).at(first)
}

/// Ordinary `@`/`.` paths are hidden in the browser until Show hidden files
/// or navigation reveals them. They remain in inventory for links and search;
/// service directories are excluded by the scanner.
pub fn hidden(path: &str) -> bool {
    okilum_core::vault_conventions::hidden(path)
}

#[derive(Clone, Default)]
pub struct Tree {
    root: PathBuf,
    folders: Arc<okilum_core::vault_conventions::Folders>,
    scope: String,
    children: BTreeMap<String, Vec<VaultEntry>>,
    kinds: BTreeMap<String, EntryKind>,
    expanded: BTreeSet<String>,
    pub rows: Rc<Vec<Row>>,
    pub cursor: Option<String>,
    selected: BTreeSet<String>,
    selection_anchor: Option<String>,
    /// Show `@`/`.` items (per-vault preference, #395).
    show_hidden: bool,
    agent_shims: BTreeSet<String>,
    /// A hidden path revealed for navigation; its branch is shown until the
    /// reveal moves elsewhere.
    revealed_hidden: Option<String>,
    titles: Arc<HashMap<String, String>>,
    /// File stems are the default; note titles are an explicit app preference.
    note_titles: bool,
    nested_listings: BTreeMap<String, (Vec<VaultEntry>, NestedBoundaries)>,
    nested_boundaries: NestedBoundaries,
}

impl Tree {
    /// Selection is window-local and contains only visible inventory identities.
    /// Modified clicks select without opening documents or expanding folders.
    pub fn select_click(&mut self, path: &str, toggle: bool, range: bool) {
        let Some(end) = self.rows.iter().position(|row| row.path == path) else {
            return;
        };
        if range {
            let start = self
                .selection_anchor
                .as_ref()
                .or(self.cursor.as_ref())
                .and_then(|anchor| self.rows.iter().position(|row| &row.path == anchor))
                .unwrap_or(end);
            if !toggle {
                self.selected.clear();
            }
            self.selected.extend(
                self.rows[start.min(end)..=start.max(end)]
                    .iter()
                    .map(|row| row.path.clone()),
            );
            if self.selection_anchor.is_none() {
                self.selection_anchor = Some(self.rows[start].path.clone());
            }
            self.cursor = Some(path.to_owned());
        } else if toggle {
            if self.selected.is_empty() {
                self.selected.extend(self.cursor.clone());
            }
            if !self.selected.remove(path) {
                self.selected.insert(path.to_owned());
            }
            self.selection_anchor = Some(path.to_owned());
            self.cursor = if self.selected.contains(path) {
                Some(path.to_owned())
            } else {
                self.selected.iter().next_back().cloned()
            };
        } else {
            self.selected = BTreeSet::from([path.to_owned()]);
            self.selection_anchor = Some(path.to_owned());
            self.cursor = Some(path.to_owned());
        }
    }

    pub fn clear_selection(&mut self) {
        self.selected.clear();
        self.selection_anchor = None;
    }

    pub fn selected_paths(&self) -> Vec<String> {
        if self.selected.is_empty() {
            self.cursor.iter().cloned().collect()
        } else {
            self.rows
                .iter()
                .filter(|row| self.selected.contains(&row.path))
                .map(|row| row.path.clone())
                .collect()
        }
    }

    /// A selected folder owns its selected descendants exactly once.
    pub fn operation_paths(&self) -> Vec<String> {
        let paths = self.selected_paths();
        paths
            .iter()
            .filter(|path| {
                !paths.iter().any(|ancestor| {
                    ancestor != *path
                        && self.is_directory(ancestor)
                        && Path::new(path).starts_with(ancestor)
                })
            })
            .cloned()
            .collect()
    }

    /// Inventory membership includes folded/hidden rows, limited to the current scope.
    pub fn can_reveal(&self, path: &str) -> bool {
        self.kinds.contains_key(path)
            && (self.scope.is_empty()
                || path
                    .strip_prefix(&self.scope)
                    .is_some_and(|tail| tail.starts_with('/')))
    }

    /// The path is in the inventory, folded, hidden or out of scope alike.
    pub fn contains(&self, path: &str) -> bool {
        self.kinds.contains_key(path)
    }

    pub fn is_directory(&self, path: &str) -> bool {
        self.kinds.get(path) == Some(&EntryKind::Directory)
    }

    pub fn expanded_paths(&self) -> &BTreeSet<String> {
        &self.expanded
    }

    pub fn restore_expanded(&mut self, expanded: BTreeSet<String>, cursor: Option<String>) {
        self.expanded = expanded;
        self.cursor = cursor;
        self.flatten();
    }

    /// Keep consecutive local operations visible until the watcher catches up.
    #[cfg(any(unix, windows))]
    pub fn entry_created(&mut self, path: &str, kind: EntryKind) {
        let identity = okilum_core::vault::note_path(Path::new(path));
        let path = identity.as_str();
        let mut entries: Vec<_> = self
            .kinds
            .iter()
            .filter(|(p, _)| p.as_str() != path)
            .map(|(path, kind)| VaultEntry {
                path: path.clone(),
                kind: *kind,
            })
            .collect();
        entries.push(VaultEntry {
            path: path.to_owned(),
            kind,
        });
        let root = self.root.clone();
        self.refresh_with_folders(&root, &entries, self.folders.clone());
    }

    /// Publish a completed local move before watcher inventory delivery.
    #[cfg(any(unix, windows))]
    pub fn note_moved(&mut self, from: &str, to: &str) {
        let entries: Vec<_> = self
            .kinds
            .iter()
            .map(|(path, kind)| VaultEntry {
                path: okilum_core::link_rewrite::moved_path(path, from, to),
                kind: *kind,
            })
            .collect();
        self.expanded = self
            .expanded
            .iter()
            .map(|p| okilum_core::link_rewrite::moved_path(p, from, to))
            .collect();
        if let Some(cursor) = &mut self.cursor {
            *cursor = okilum_core::link_rewrite::moved_path(cursor, from, to);
        }
        self.selected = self
            .selected
            .iter()
            .map(|p| okilum_core::link_rewrite::moved_path(p, from, to))
            .collect();
        if let Some(anchor) = &mut self.selection_anchor {
            *anchor = okilum_core::link_rewrite::moved_path(anchor, from, to);
        }
        let root = self.root.clone();
        self.refresh_with_folders(&root, &entries, self.folders.clone());
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn refresh(&mut self, root: &Path, entries: &[VaultEntry]) {
        self.refresh_with_folders(
            root,
            entries,
            okilum_core::vault_conventions::defaults().clone(),
        );
    }

    pub fn refresh_with_folders(
        &mut self,
        root: &Path,
        entries: &[VaultEntry],
        folders: Arc<okilum_core::vault_conventions::Folders>,
    ) {
        self.set_root(root);
        self.folders = folders;
        self.replace_entries(entries);
    }

    fn set_root(&mut self, root: &Path) {
        if self.root != root {
            *self = Self {
                note_titles: self.note_titles,
                ..Self::default()
            };
            self.root = root.to_path_buf();
        }
    }

    fn replace_entries(&mut self, entries: &[VaultEntry]) {
        self.install(Listing::with_labels(
            entries,
            self.note_titles,
            &self.titles,
        ));
    }

    fn install(&mut self, listing: Listing) {
        self.children = listing.children;
        self.kinds = listing.kinds;
        self.expanded
            .retain(|p| self.kinds.get(p) == Some(&EntryKind::Directory));
        if self
            .cursor
            .as_ref()
            .is_some_and(|p| !self.kinds.contains_key(p))
        {
            self.cursor = None;
        }
        self.flatten();
    }

    /// `listing` is this vault's [`Listing`] when a worker already built it.
    pub fn refresh_from_vault(
        &mut self,
        root: &Path,
        vault: &okilum_core::Vault,
        listing: Option<Listing>,
    ) {
        self.set_root(root);
        self.folders = vault.folders().clone();
        self.nested_boundaries = vault.nested_boundaries().clone();
        if self.nested_listings.is_empty() {
            match listing.filter(|_| self.titles.is_empty()) {
                Some(listing) => self.install(listing),
                None => self.replace_entries(&vault.entries),
            }
            return;
        }
        let visible_boundaries: Vec<_> = vault
            .entries
            .iter()
            .filter_map(|entry| {
                (entry.kind == EntryKind::Directory
                    && vault.nested_boundaries().contains_key(&entry.path))
                .then_some(Path::new(&entry.path))
            })
            .collect();
        self.nested_listings.retain(|folder, _| {
            visible_boundaries
                .iter()
                .any(|boundary| Path::new(folder).starts_with(boundary))
        });
        let mut entries = vault.entries.clone();
        for (children, markers) in self.nested_listings.values() {
            entries.extend(children.iter().cloned());
            for (path, marker) in markers {
                self.nested_boundaries
                    .entry(path.clone())
                    .or_insert_with(|| marker.clone());
            }
        }
        self.replace_entries(&entries);
    }

    pub fn set_nested_listing(
        &mut self,
        folder: String,
        entries: Vec<VaultEntry>,
        markers: NestedBoundaries,
    ) {
        self.nested_listings.retain(|path, _| {
            Path::new(path)
                .strip_prefix(&folder)
                .ok()
                .is_none_or(|suffix| {
                    suffix.components().next().is_none_or(|first| {
                        let child = Path::new(&folder).join(first.as_os_str());
                        entries.iter().any(|entry| {
                            entry.kind == EntryKind::Directory && Path::new(&entry.path) == child
                        })
                    })
                })
        });
        self.nested_listings.insert(folder, (entries, markers));
    }

    pub fn nested_listing_folders(&self) -> impl Iterator<Item = &str> {
        self.nested_listings.keys().map(String::as_str)
    }

    /// Titles are an existing source projection; never read files while browsing.
    pub fn set_titles(&mut self, titles: Arc<HashMap<String, String>>) {
        if Arc::ptr_eq(&self.titles, &titles) {
            return;
        }
        self.titles = titles;
        if !self.note_titles {
            return;
        }
        self.sort_children();
        self.flatten();
    }

    pub fn set_note_titles(&mut self, enabled: bool) -> bool {
        if self.note_titles == enabled {
            return false;
        }
        self.note_titles = enabled;
        self.sort_children();
        self.flatten();
        true
    }

    fn sort_children(&mut self) {
        sort_children(&mut self.children, self.note_titles, &self.titles);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn scope_to(&mut self, path: &str) {
        if self.scope != path {
            self.clear_selection();
        }
        self.scope = path.to_owned();
        self.flatten();
    }

    /// The folder the tree lists: the vault root («»), or a project's folder.
    /// New note / New folder with nothing selected land here (#1512).
    pub fn scope(&self) -> &str {
        &self.scope
    }

    /// Every folder below the tree's root in path order, hidden ones only
    /// while Show hidden is on: the inline create row's destinations (#1512).
    #[cfg(any(unix, windows))]
    pub fn folders(&self) -> Vec<String> {
        let prefix = if self.scope.is_empty() {
            String::new()
        } else {
            format!("{}/", self.scope)
        };
        self.kinds
            .range(prefix.clone()..)
            .take_while(|(path, _)| path.starts_with(&prefix))
            .filter(|(path, kind)| {
                **kind == EntryKind::Directory
                    && (self.show_hidden || !hidden(&path[prefix.len()..]))
            })
            .map(|(path, _)| path.clone())
            .collect()
    }

    fn flatten(&mut self) {
        let mut rows = Vec::new();
        let mut stack = vec![(self.scope.clone(), 0)];
        // Each path is visited once even if an inventory ever lists it twice.
        let mut visited = BTreeSet::new();
        // Stack items identify a directory to visit, or a row. Iterative traversal
        // avoids dependence on call stack depth for arbitrary nested vaults.
        while let Some((path, depth)) = stack.pop() {
            if !visited.insert(path.clone()) {
                continue;
            }
            if path != self.scope {
                let kind = self.kinds[&path];
                let index = self.is_index_note(&path);
                // The vault index is the permanent header, not a duplicate list
                // item. Inventory identity and folder-index resolution stay intact.
                if !(index && self.scope.is_empty() && !path.contains('/')) {
                    rows.push(Row {
                        hidden: (self.agent_file(&path)
                            || self.agent_folder(&path)
                            || hidden(&path))
                            && !self.shown_index(&path),
                        index,
                        agent_rules: (kind == EntryKind::Directory)
                            .then(|| self.rules_of(&path))
                            .flatten(),
                        agent_shim: self.agent_shims.contains(&path),
                        nested_boundary: self
                            .nested_boundaries
                            .get(&path)
                            .filter(|_| kind == EntryKind::Directory)
                            .cloned(),
                        label: tree_label(&path, kind, self.note_titles, &self.titles),
                        expanded: self.expanded.contains(&path),
                        kind,
                        archived: self.folders.archived(&path),
                        path: path.clone(),
                        depth: depth - 1,
                    });
                }
                if kind != EntryKind::Directory || !self.expanded.contains(&path) {
                    continue;
                }
            }
            if let Some(children) = self.children.get(&path) {
                stack.extend(
                    children
                        .iter()
                        .rev()
                        .filter(|e| self.visible(&e.path))
                        .map(|e| (e.path.clone(), depth + 1)),
                );
            }
        }
        self.rows = Rc::new(rows);
        self.selected
            .retain(|p| self.rows.iter().any(|row| &row.path == p));
        if self
            .selection_anchor
            .as_ref()
            .is_some_and(|p| !self.rows.iter().any(|row| &row.path == p))
        {
            self.selection_anchor = None;
        }
        // Never fall back to a neighbour: a cursor that is not shown is
        // cleared rather than moved to an unrelated row (#395).
        if self
            .cursor
            .as_ref()
            .is_some_and(|p| !self.rows.iter().any(|r| &r.path == p))
        {
            self.cursor = None;
        }
    }

    fn visible(&self, path: &str) -> bool {
        !self.hidden_by_preference(path)
            || self.shown_index(path)
            || self
                .revealed_hidden
                .as_deref()
                .is_some_and(|target| target == path || target.starts_with(&format!("{path}/")))
    }

    /// Only an exact Markdown direct child supplies a folder badge. No I/O.
    pub fn rules_of(&self, folder: &str) -> Option<String> {
        let path = if folder.is_empty() {
            "AGENTS.md".to_owned()
        } else {
            format!("{folder}/AGENTS.md")
        };
        (self.kinds.get(&path) == Some(&EntryKind::Markdown)).then_some(path)
    }

    pub fn set_agent_shims(&mut self, shims: BTreeSet<String>) -> bool {
        if self.agent_shims != shims {
            self.agent_shims = shims;
            self.flatten();
            true
        } else {
            false
        }
    }

    /// Agent configuration directories follow the hidden-files preference.
    fn agent_folder(&self, path: &str) -> bool {
        std::iter::once(path)
            .chain(path.rmatch_indices('/').map(|(at, _)| &path[..at]))
            .any(|ancestor| {
                matches!(
                    ancestor.rsplit('/').next(),
                    Some(".claude" | ".agents" | ".codex")
                ) && self.kinds.get(ancestor) == Some(&EntryKind::Directory)
            })
    }

    fn agent_file(&self, path: &str) -> bool {
        self.kinds.get(path) != Some(&EntryKind::Directory)
            && okilum_core::quick_open::is_agent_file(path)
    }

    /// `folder`'s index note, read from the tree inventory (no I/O): the
    /// same rule as [`folder_index`] (#1099).
    pub fn index_of(&self, folder: &str) -> FolderIndex {
        self.children
            .get(folder)
            .map_or(FolderIndex::None, |children| index_among(children.iter()))
    }

    /// Whether `path` is its folder's (only) index note.
    pub fn is_index_note(&self, path: &str) -> bool {
        index_name(path)
            && self.kinds.get(path) == Some(&EntryKind::Markdown)
            && self.index_of(parent(path).unwrap_or("")) == FolderIndex::One(path.to_owned())
    }

    /// An index note is listed whenever its folder is (#1512): its own `@`
    /// does not hide it, a hidden folder above it still does.
    fn shown_index(&self, path: &str) -> bool {
        parent(path).is_none_or(|folder| !hidden(folder)) && self.is_index_note(path)
    }

    pub fn show_hidden(&self) -> bool {
        self.show_hidden
    }

    /// Whether Show hidden files being off hides `path`. Recent, Pinned and
    /// Inbox use this so they list what the tree lists (#635); a navigation
    /// reveal and a folder's index row (#1512) apply to the tree only.
    pub fn hidden_by_preference(&self, path: &str) -> bool {
        !self.show_hidden && (self.agent_file(path) || self.agent_folder(path) || hidden(path))
    }

    pub fn set_show_hidden(&mut self, show: bool) {
        if self.show_hidden != show {
            self.show_hidden = show;
            self.flatten();
        }
    }

    pub fn reveal(&mut self, path: &str) -> Option<usize> {
        // A previously revealed hidden branch goes away again (#395).
        self.revealed_hidden =
            (self.hidden_by_preference(path) && !self.shown_index(path)).then(|| path.to_owned());
        if !self.kinds.contains_key(path) {
            // Not in this inventory: select nothing rather than a neighbour.
            self.cursor = None;
            self.flatten();
            return None;
        }
        let mut ancestor = parent(path);
        while let Some(p) = ancestor {
            if self.kinds.get(p) == Some(&EntryKind::Directory) {
                self.expanded.insert(p.to_string());
            }
            ancestor = parent(p);
        }
        self.cursor = Some(path.to_string());
        self.flatten();
        self.cursor_index()
    }

    pub fn cursor_index(&self) -> Option<usize> {
        self.rows
            .iter()
            .position(|r| Some(&r.path) == self.cursor.as_ref())
    }

    pub fn step(&mut self, delta: isize) {
        if self.rows.is_empty() {
            self.cursor = None;
            return;
        }
        let ix = self
            .cursor_index()
            .map(|i| (i as isize + delta).clamp(0, self.rows.len() as isize - 1) as usize)
            .unwrap_or(if delta < 0 { self.rows.len() - 1 } else { 0 });
        self.cursor = Some(self.rows[ix].path.clone());
    }

    pub fn toggle(&mut self, path: &str) {
        if self.kinds.get(path) != Some(&EntryKind::Directory) {
            return;
        }
        self.cursor = Some(path.to_string());
        if !self.expanded.remove(path) {
            self.expanded.insert(path.to_string());
        }
        self.flatten();
    }

    /// The chevron (#1512): open or close `path` and leave the selection
    /// where it is; a selection inside a closed folder moves up to it rather
    /// than disappearing.
    pub fn set_expanded(&mut self, path: &str, expand: bool) {
        if self.kinds.get(path) != Some(&EntryKind::Directory) {
            return;
        }
        if expand {
            self.expanded.insert(path.to_owned());
        } else {
            self.expanded.remove(path);
            if self
                .cursor
                .as_ref()
                .is_some_and(|c| c.starts_with(&format!("{path}/")))
            {
                self.cursor = Some(path.to_owned());
            }
        }
        self.flatten();
    }

    /// Folders header «Collapse all» (#410).
    pub fn collapse_all(&mut self) {
        self.expanded.clear();
        self.flatten();
    }

    /// Settings «Show the open note in the file tree» (#1762): like
    /// [`Tree::reveal`], but a collapsed folder with more than
    /// `max_children` entries stays closed and is selected instead, so a
    /// note deep in an archive does not flood the tree. Folders the user
    /// already opened stay as they are; nothing is collapsed.
    pub fn auto_reveal(&mut self, path: &str, max_children: usize) -> Option<usize> {
        if !self.kinds.contains_key(path) {
            return self.reveal(path);
        }
        let mut ancestors = Vec::new();
        let mut ancestor = parent(path);
        while let Some(p) = ancestor {
            if self.kinds.get(p) == Some(&EntryKind::Directory) {
                ancestors.push(p);
            }
            ancestor = parent(p);
        }
        let inside_scope = |p: &str| {
            self.scope.is_empty()
                || p.strip_prefix(&self.scope)
                    .is_some_and(|tail| tail.starts_with('/'))
        };
        // Outermost first: the first oversized closed folder is where it stops.
        let stop = ancestors.iter().rev().copied().find(|p| {
            inside_scope(p)
                && !self.expanded.contains(*p)
                && self.children.get(*p).map_or(0, Vec::len) > max_children
        });
        let Some(stop) = stop.map(str::to_owned) else {
            return self.reveal(path);
        };
        for p in ancestors {
            if p.len() < stop.len() {
                self.expanded.insert(p.to_owned());
            }
        }
        self.revealed_hidden =
            (hidden(&stop) && !self.show_hidden && !self.shown_index(&stop)).then(|| stop.clone());
        self.cursor = Some(stop);
        self.flatten();
        self.cursor_index()
    }

    /// Opening a note with auto-reveal off (#1762): select its row only if
    /// it is already listed. No folder opens and no hidden branch appears;
    /// a note that is not listed leaves nothing selected rather than a
    /// neighbour (#395).
    pub fn select_if_listed(&mut self, path: &str) -> Option<usize> {
        self.cursor = self
            .rows
            .iter()
            .any(|row| row.path == path)
            .then(|| path.to_owned());
        self.cursor_index()
    }

    /// «Focus current» (#410): only the path to `path` stays open.
    pub fn focus(&mut self, path: &str) -> Option<usize> {
        self.expanded.clear();
        self.reveal(path)
    }

    /// Expand or collapse `path` together with every folder below it
    /// (⌥-click, ⌥→/⌥←, folder context menu; #410). Only the expanded set
    /// changes: rows are built for what is visible, so a large subtree costs
    /// one pass over its folder names, not a render of its notes.
    pub fn set_subtree(&mut self, path: &str, expand: bool) {
        if self.kinds.get(path) != Some(&EntryKind::Directory) {
            return;
        }
        let prefix = format!("{path}/");
        if expand {
            let below = self
                .kinds
                .range(prefix.clone()..)
                .take_while(|(p, _)| p.starts_with(&prefix))
                .filter(|(p, kind)| **kind == EntryKind::Directory && self.visible(p))
                .map(|(p, _)| p.clone())
                .collect::<Vec<_>>();
            self.expanded.insert(path.to_owned());
            self.expanded.extend(below);
        } else {
            self.expanded
                .retain(|p| p != path && !p.starts_with(&prefix));
            // The cursor may now be inside a closed folder: keep it on the
            // folder rather than clearing it.
            if self.cursor.as_ref().is_some_and(|c| c.starts_with(&prefix)) {
                self.cursor = Some(path.to_owned());
            }
        }
        self.flatten();
    }

    /// Closest existing directory for a proposed new path, including collapsed branches.
    #[cfg(any(unix, windows))]
    pub fn creation_parent(&self, path: &Path) -> String {
        path.parent()
            .into_iter()
            .flat_map(Path::ancestors)
            .filter_map(Path::to_str)
            .find(|p| self.kinds.get(*p) == Some(&EntryKind::Directory))
            .unwrap_or("")
            .to_owned()
    }

    /// Destination for creation from the selected tree row, even in a collapsed branch.
    #[cfg(any(unix, windows))]
    pub fn selected_creation_folder(&self) -> Option<String> {
        let cursor = self.cursor.as_deref()?;
        match self.kinds.get(cursor)? {
            EntryKind::Directory => Some(cursor.to_owned()),
            _ => Some(parent(cursor).unwrap_or("").to_owned()),
        }
    }

    /// The folder ⌥→/⌥← act on: the cursor folder, or a note's parent.
    pub fn cursor_folder(&self) -> Option<String> {
        let cursor = self.cursor.as_deref()?;
        if self.kinds.get(cursor) == Some(&EntryKind::Directory) {
            Some(cursor.to_owned())
        } else {
            parent(cursor).map(str::to_owned)
        }
    }

    pub fn right(&mut self) {
        let Some(ix) = self.cursor_index() else {
            self.step(1);
            return;
        };
        let row = &self.rows[ix];
        if row.kind == EntryKind::Directory {
            if !row.expanded {
                let path = row.path.clone();
                self.toggle(&path);
            } else if self.rows.get(ix + 1).is_some_and(|r| r.depth > row.depth) {
                self.step(1);
            }
        }
    }

    pub fn left(&mut self) {
        let Some(ix) = self.cursor_index() else {
            return;
        };
        let row = &self.rows[ix];
        if row.kind == EntryKind::Directory && row.expanded {
            let path = row.path.clone();
            self.toggle(&path);
        } else {
            self.cursor = parent(&row.path)
                .map(str::to_string)
                .or(self.cursor.clone());
        }
    }
}

fn sort_children(
    all: &mut BTreeMap<String, Vec<VaultEntry>>,
    note_titles: bool,
    titles: &HashMap<String, String>,
) {
    for children in all.values_mut() {
        // The folder's index note leads its folder, above subfolders (#1512).
        let index = match index_among(children.iter()) {
            FolderIndex::One(path) => Some(path),
            _ => None,
        };
        // Labels compare without letter case, as file managers list them:
        // byte order put every lowercase name after all uppercase ones
        // (#2773). The exact label, then the unique path, keep the order
        // total and deterministic.
        children.sort_by_cached_key(|entry| {
            let label = tree_label(&entry.path, entry.kind, note_titles, titles);
            (
                index.as_deref() != Some(entry.path.as_str()),
                entry.kind != EntryKind::Directory,
                label.to_lowercase(),
                label,
                entry.path.clone(),
            )
        });
    }
}

/// The sorted children of every folder: the part of a refresh that grows with
/// the vault. It reads no preference, so a worker can build it (#4107).
pub struct Listing {
    children: BTreeMap<String, Vec<VaultEntry>>,
    kinds: BTreeMap<String, EntryKind>,
}

impl Listing {
    /// A new vault's listing. No note has a title yet, so every label is its
    /// file name, whether titles are shown or not.
    pub fn new(entries: &[VaultEntry]) -> Self {
        Self::with_labels(entries, false, &HashMap::new())
    }

    fn with_labels(
        entries: &[VaultEntry],
        note_titles: bool,
        titles: &HashMap<String, String>,
    ) -> Self {
        let mut children: BTreeMap<String, Vec<VaultEntry>> = BTreeMap::new();
        let mut kinds = BTreeMap::new();
        // Hidden items are kept and filtered at flatten time, so a reveal or
        // the Show hidden toggle can bring them back without a rescan.
        let mut rejected = Vec::new();
        for entry in entries {
            if okilum_core::vault::service_path(Path::new(&entry.path)) {
                continue;
            }
            // The root itself, a leading slash or an empty segment would make
            // "" its own child and the traversal endless (#922).
            if !tree_path(&entry.path) {
                rejected.push(entry.path.as_str());
                continue;
            }
            kinds.insert(entry.path.clone(), entry.kind);
            let parent = parent(&entry.path).unwrap_or_default();
            children
                .entry(parent.to_string())
                .or_default()
                .push(entry.clone());
        }
        // Refresh runs per inventory change; keep one bounded line per refresh.
        if let Some(examples) = rejected
            .get(..rejected.len().min(3))
            .filter(|e| !e.is_empty())
        {
            diagnostic_error!(
                "File tree ignored {} entries with invalid vault paths, e.g. {examples:?}",
                rejected.len()
            );
        }
        // A progressive inventory can contain only one known note. Its path
        // supplies ancestry, but never implies that unknown siblings are absent.
        let mut ancestors = BTreeSet::new();
        for entry in entries.iter().filter(|entry| tree_path(&entry.path)) {
            let mut next = parent(&entry.path);
            while let Some(path) = next {
                if !kinds.contains_key(path) {
                    ancestors.insert(path.to_string());
                }
                next = parent(path);
            }
        }
        for path in ancestors {
            kinds.insert(path.clone(), EntryKind::Directory);
            children
                .entry(parent(&path).unwrap_or_default().to_string())
                .or_default()
                .push(VaultEntry {
                    path,
                    kind: EntryKind::Directory,
                });
        }
        sort_children(&mut children, note_titles, titles);
        Self { children, kinds }
    }
}

/// Rows and sort keys share the exact same label policy. Other Reader surfaces
/// keep their own title projection; this never changes document identity.
fn tree_label(
    path: &str,
    kind: EntryKind,
    note_titles: bool,
    titles: &HashMap<String, String>,
) -> String {
    match kind {
        EntryKind::Markdown if note_titles => titles
            .get(path)
            .cloned()
            .unwrap_or_else(|| okilum_core::Vault::title_of(path)),
        EntryKind::Markdown => okilum_core::Vault::title_of(path),
        _ => path.rsplit('/').next().unwrap_or(path).to_owned(),
    }
}

/// A vault-relative tree path: non-empty, `/`-separated, no empty or dot segments.
/// A folder's index note (#1099): `@index.md` directly inside `folder`
/// (`""` is the vault root), any letter case.
#[derive(Debug, PartialEq, Eq)]
pub enum FolderIndex {
    None,
    One(String),
    /// Several spellings on a case-sensitive file system: never picked.
    Several,
}

pub fn folder_index(folder: &str, entries: &[VaultEntry]) -> FolderIndex {
    index_among(
        entries
            .iter()
            .filter(|entry| parent(&entry.path).unwrap_or("") == folder),
    )
}

fn index_name(path: &str) -> bool {
    okilum_core::vault_conventions::index_name(path)
}

/// The index note among one folder's direct children.
fn index_among<'a>(children: impl Iterator<Item = &'a VaultEntry>) -> FolderIndex {
    let found = okilum_core::vault_conventions::index_candidates(
        children
            .filter(|entry| entry.kind == EntryKind::Markdown)
            .map(|entry| entry.path.as_str()),
    );
    match found.as_slice() {
        [] => FolderIndex::None,
        [path] => FolderIndex::One((*path).to_owned()),
        _ => FolderIndex::Several,
    }
}

fn tree_path(path: &str) -> bool {
    !path.is_empty()
        && path
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

fn parent(path: &str) -> Option<&str> {
    path.rsplit_once('/').map(|(p, _)| p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn earlier_roots_count_only_visible_past_root_folders() {
        let paths = [
            "AI",
            "AI/Notes",
            "Business",
            "Dev",
            "Finance",
            "Readme.md",
            "Health",
            "Health/Areas",
            "Health/Areas/Current",
            "Health/Areas/Current/note.md",
            "Healthcare",
            "Healthcare/else.md",
        ];
        let rows = paths
            .into_iter()
            .map(|path| {
                Some(Row {
                    path: path.into(),
                    label: path.rsplit('/').next().unwrap().into(),
                    kind: if path.ends_with(".md") {
                        EntryKind::Markdown
                    } else {
                        EntryKind::Directory
                    },
                    depth: path.matches('/').count(),
                    expanded: true,
                    archived: false,
                    hidden: false,
                    index: false,
                    agent_rules: None,
                    agent_shim: false,
                    nested_boundary: None,
                })
            })
            .collect();
        let source = Ancestors::new(rows);
        assert!(source.earlier_roots(0).is_empty());
        assert!(
            source.earlier_roots(1).is_empty(),
            "current root is not an earlier sibling"
        );
        let (parents, earlier) = source.context(9);
        assert_eq!(
            earlier
                .iter()
                .map(|row| row.path.as_str())
                .collect::<Vec<_>>(),
            ["AI", "Business", "Dev", "Finance"]
        );
        assert_eq!(
            parents
                .iter()
                .map(|row| row.path.as_str())
                .collect::<Vec<_>>(),
            ["Health", "Health/Areas", "Health/Areas/Current"]
        );
        let (parents, earlier) = source.context(6);
        assert_eq!(
            earlier.len(),
            4,
            "root boundary excludes that root and root-level files"
        );
        assert_eq!(parents[0].path, "Health");
        assert_eq!(
            source.earlier_roots(11).len(),
            5,
            "Health is a sibling of Healthcare, not its parent"
        );
        assert!(source.earlier_roots(paths.len()).is_empty());
    }

    #[test]
    fn issue2681_toggle_range_refresh_scope_and_parent_selection() {
        let mut tree = Tree::default();
        let root = Path::new("synthetic-vault");
        let entries: Vec<_> = [
            ("Folder", EntryKind::Directory),
            ("Folder/Child.md", EntryKind::Markdown),
            ("A.md", EntryKind::Markdown),
            ("B.md", EntryKind::Markdown),
            ("C.md", EntryKind::Markdown),
        ]
        .into_iter()
        .map(|(path, kind)| VaultEntry {
            path: path.into(),
            kind,
        })
        .collect();
        tree.refresh(root, &entries);
        tree.select_click("A.md", false, false);
        tree.select_click("C.md", true, false);
        assert_eq!(tree.selected_paths(), ["A.md", "C.md"]);
        tree.select_click("C.md", true, false);
        assert_eq!(tree.selected_paths(), ["A.md"]);
        tree.select_click("A.md", false, false);
        tree.select_click("C.md", false, true);
        assert_eq!(tree.selected_paths(), ["A.md", "B.md", "C.md"]);
        tree.select_click("B.md", false, true);
        assert_eq!(
            tree.selected_paths(),
            ["A.md", "B.md"],
            "Shift retains its original anchor"
        );
        tree.toggle("Folder");
        tree.select_click("Folder", false, false);
        tree.select_click("Folder/Child.md", true, false);
        assert_eq!(tree.selected_paths(), ["Folder", "Folder/Child.md"]);
        assert_eq!(tree.operation_paths(), ["Folder"]);
        tree.toggle("Folder");
        assert_eq!(
            tree.selected_paths(),
            ["Folder"],
            "folded descendants cannot be invisible mutation targets"
        );
        tree.select_click("Folder", true, false);
        assert!(tree.selected_paths().is_empty());
        tree.select_click("A.md", false, false);
        tree.select_click("B.md", true, false);
        tree.refresh(
            root,
            &entries
                .iter()
                .filter(|e| e.path != "B.md")
                .cloned()
                .collect::<Vec<_>>(),
        );
        assert_eq!(tree.selected_paths(), ["A.md"]);
        tree.refresh(Path::new("another-vault"), &entries);
        assert!(
            tree.selected_paths().is_empty(),
            "another vault must never inherit selection"
        );
    }

    #[test]
    fn issue1587_agent_folders_and_files_follow_the_existing_toggle() {
        use EntryKind::*;
        let mut entries = vec![
            entry("Project", Directory),
            entry("Project/AGENTS.md", Markdown),
            entry("Project/CLAUDE.md", Markdown),
            entry("Project/GEMINI.md", Markdown),
            entry("Other", Directory),
            entry("Other/AGENTS.md", Directory),
            entry("Other/sub", Directory),
            entry("Other/sub/AGENTS.md", Markdown),
        ];
        for folder in [".claude", ".agents", ".codex"] {
            entries.push(entry(&format!("Project/{folder}"), Directory));
            entries.push(entry(&format!("Project/{folder}/rules.md"), Markdown));
        }
        let mut tree = Tree::default();
        tree.refresh(Path::new("/vault"), &entries);
        tree.set_subtree("Project", true);
        tree.set_agent_shims(BTreeSet::from(["Project/CLAUDE.md".into()]));
        assert_eq!(tree.rules_of("Project"), Some("Project/AGENTS.md".into()));
        assert_eq!(
            tree.rules_of("Other"),
            None,
            "a namesake directory is not rules"
        );
        assert_eq!(tree.rules_of(""), None);
        assert_eq!(
            tree.rows
                .iter()
                .find(|r| r.path == "Project")
                .unwrap()
                .agent_rules
                .as_deref(),
            Some("Project/AGENTS.md")
        );
        assert!(!tree.rows.iter().any(|r| r.path.starts_with("Project/")));
        tree.set_show_hidden(true);
        tree.set_subtree("Project", true);
        for entry in entries.iter().filter(|e| e.path.starts_with("Project/")) {
            assert!(
                tree.rows.iter().any(|r| r.path == entry.path),
                "{}",
                entry.path
            );
        }
        assert!(
            tree.rows
                .iter()
                .find(|r| r.path == "Project/CLAUDE.md")
                .unwrap()
                .agent_shim
        );
        assert!(
            !tree
                .rows
                .iter()
                .find(|r| r.path == "Project/GEMINI.md")
                .unwrap()
                .agent_shim,
            "real rules are hidden by the existing broad rule, never classified as shims"
        );
        tree.set_show_hidden(false);
        assert!(!tree.rows.iter().any(|r| r.path.starts_with("Project/")));
        tree.refresh(Path::new("/vault"), &[entry("Project", Directory)]);
        assert_eq!(
            tree.rules_of("Project"),
            None,
            "deleted rules remove the badge"
        );
    }

    #[test]
    fn default_tree_labels_and_sort_use_file_names() {
        let mut tree = Tree::default();
        tree.refresh(
            Path::new("/no-filesystem-reads"),
            &[
                entry("z.md", EntryKind::Markdown),
                entry("a.MD", EntryKind::Markdown),
                entry("Folder", EntryKind::Directory),
                entry("data.csv", EntryKind::Attachment),
            ],
        );
        tree.set_titles(Arc::new(HashMap::from([
            ("a.MD".into(), "Zebra title".into()),
            ("z.md".into(), "Alpha title".into()),
            ("data.csv".into(), "Not an attachment label".into()),
        ])));
        assert_eq!(
            tree.rows
                .iter()
                .map(|r| (r.path.as_str(), r.label.as_str()))
                .collect::<Vec<_>>(),
            [
                ("Folder", "Folder"),
                ("a.MD", "a"),
                ("data.csv", "data.csv"),
                ("z.md", "z"),
            ],
            "LABEL1834: default rows and sort must match file names on disk"
        );
        tree.cursor = Some("z.md".into());
        tree.set_note_titles(true);
        assert_eq!(
            tree.rows
                .iter()
                .map(|r| r.label.as_str())
                .collect::<Vec<_>>(),
            ["Folder", "Alpha title", "data.csv", "Zebra title"]
        );
        assert_eq!(tree.cursor.as_deref(), Some("z.md"));
        tree.set_note_titles(false);
        assert_eq!(tree.rows[1].label, "a");
        assert_eq!(tree.cursor.as_deref(), Some("z.md"));
        let rows = tree.rows.clone();
        tree.set_note_titles(false);
        assert!(
            Rc::ptr_eq(&rows, &tree.rows),
            "unchanged mode must not rebuild rows"
        );
    }

    #[test]
    fn index_reveal_and_rename_keep_path_identity_in_both_label_modes() {
        let mut tree = Tree::default();
        tree.refresh(
            Path::new("/no-filesystem-reads"),
            &[
                entry("Area", EntryKind::Directory),
                entry("Area/@index.md", EntryKind::Markdown),
                entry("Area/actual.md", EntryKind::Markdown),
            ],
        );
        tree.set_titles(Arc::new(HashMap::from([
            ("Area/@index.md".into(), "Zeta index title".into()),
            ("Area/actual.md".into(), "Alpha title".into()),
        ])));
        for titles in [false, true] {
            tree.set_note_titles(titles);
            let ix = tree.reveal("Area/actual.md").unwrap();
            assert_eq!(tree.rows[ix].path, "Area/actual.md");
            assert_eq!(
                tree.rows[ix].label,
                if titles { "Alpha title" } else { "actual" }
            );
            assert_eq!(
                tree.rows[1].path, "Area/@index.md",
                "the index remains first"
            );
            assert_eq!(
                tree.rows[1].label,
                if titles { "Zeta index title" } else { "@index" }
            );
        }
        tree.set_note_titles(false);
        tree.note_moved("Area/actual.md", "Area/renamed.md");
        let ix = tree.reveal("Area/renamed.md").unwrap();
        assert_eq!(tree.rows[ix].label, "renamed");
        assert!(!tree.can_reveal("Area/actual.md"));
    }

    #[test]
    fn reveal_eligibility_includes_hidden_folded_entries_but_respects_scope() {
        let mut tree = Tree::default();
        tree.refresh(
            Path::new("/fixture"),
            &[
                VaultEntry {
                    path: "Project/_Hidden.md".into(),
                    kind: EntryKind::Markdown,
                },
                VaultEntry {
                    path: "Other.md".into(),
                    kind: EntryKind::Markdown,
                },
            ],
        );
        tree.collapse_all();
        assert!(tree.can_reveal("Project/_Hidden.md"));
        assert!(tree.can_reveal("Other.md"));
        assert!(!tree.can_reveal("Missing.md"));
        tree.scope_to("Project");
        assert!(tree.can_reveal("Project/_Hidden.md"));
        assert!(!tree.can_reveal("Other.md"));
        tree.scope_to("Proj");
        assert!(
            !tree.can_reveal("Project/_Hidden.md"),
            "whole path segments only"
        );
    }

    /// #2773: every incremental path (create, rename, title change) and a
    /// fresh rebuild list labels without regard to letter case.
    #[test]
    fn issue2773_mixed_case_labels_sort_case_insensitively_on_every_path() {
        fn labels(tree: &Tree) -> Vec<String> {
            tree.rows.iter().map(|row| row.label.clone()).collect()
        }
        fn rebuilt(tree: &Tree, titles: &Arc<HashMap<String, String>>) -> Vec<String> {
            let mut fresh = Tree::default();
            fresh.set_note_titles(tree.note_titles);
            fresh.refresh(
                Path::new("/issue2773-vault"),
                &tree
                    .kinds
                    .iter()
                    .map(|(path, kind)| entry(path, *kind))
                    .collect::<Vec<_>>(),
            );
            fresh.set_titles(titles.clone());
            labels(&fresh)
        }
        let mut tree = Tree::default();
        tree.refresh(
            Path::new("/issue2773-vault"),
            &[
                entry("Bravo.md", EntryKind::Markdown),
                entry("Vega-2.md", EntryKind::Markdown),
                entry("Vega.md", EntryKind::Markdown),
            ],
        );
        tree.cursor = Some("Vega.md".into());
        let none = Arc::new(HashMap::new());
        assert_eq!(labels(&tree), ["Bravo", "Vega", "Vega-2"]);

        // Create: a lowercase-initial note joins its alphabetical place
        // instead of trailing every uppercase-initial note.
        tree.entry_created("apple-2026-10-16.md", EntryKind::Markdown);
        tree.cursor = Some("apple-2026-10-16.md".into());
        assert_eq!(
            labels(&tree),
            ["apple-2026-10-16", "Bravo", "Vega", "Vega-2"],
            "ISSUE2773 created lowercase note must sort before Bravo, not after Vega"
        );
        for path in ["IREN report.md", "IonQ report.md", "VEGA.md"] {
            tree.entry_created(path, EntryKind::Markdown);
        }
        let expected = [
            "apple-2026-10-16",
            "Bravo",
            "IonQ report",
            "IREN report",
            "VEGA",
            "Vega",
            "Vega-2",
        ];
        assert_eq!(labels(&tree), expected, "ISSUE2773 mixed-case creates");
        assert_eq!(labels(&tree), rebuilt(&tree, &none));
        assert_eq!(tree.cursor.as_deref(), Some("apple-2026-10-16.md"));

        // Rename: the moved note leaves its obsolete position.
        tree.note_moved("Bravo.md", "zulu.md");
        assert_eq!(
            labels(&tree),
            [
                "apple-2026-10-16",
                "IonQ report",
                "IREN report",
                "VEGA",
                "Vega",
                "Vega-2",
                "zulu",
            ],
            "ISSUE2773 renamed note"
        );
        assert_eq!(labels(&tree), rebuilt(&tree, &none));

        // Title change on save / external update, with note titles shown.
        tree.set_note_titles(true);
        let titles = Arc::new(HashMap::from([
            ("zulu.md".into(), "alpha title".into()),
            ("Vega-2.md".into(), "Beta title".into()),
        ]));
        tree.set_titles(titles.clone());
        assert_eq!(
            labels(&tree),
            [
                "alpha title",
                "apple-2026-10-16",
                "Beta title",
                "IonQ report",
                "IREN report",
                "VEGA",
                "Vega",
            ],
            "ISSUE2773 retitled notes"
        );
        assert_eq!(labels(&tree), rebuilt(&tree, &titles));
        assert_eq!(tree.cursor.as_deref(), Some("apple-2026-10-16.md"));
    }

    #[test]
    fn cached_titles_sort_by_display_name_keep_paths_and_refresh_without_io() {
        let mut tree = Tree::default();
        let entries = vec![
            entry("z.md", EntryKind::Markdown),
            entry("a.md", EntryKind::Markdown),
            entry("b.md", EntryKind::Markdown),
            entry("plain.md", EntryKind::Markdown),
            entry("Folder", EntryKind::Directory),
            entry("photo.png", EntryKind::Attachment),
        ];
        // A nonexistent root is a positive control against filesystem reads.
        tree.refresh(Path::new("/nonexistent-title-fixture"), &entries);
        let titles = Arc::new(HashMap::from([
            ("z.md".into(), "Alpha".into()),
            ("a.md".into(), "Same.md".into()),
            ("b.md".into(), "Same.md".into()),
        ]));
        tree.set_note_titles(true);
        tree.set_titles(titles.clone());
        assert_eq!(
            tree.rows
                .iter()
                .map(|r| (r.path.as_str(), r.label.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("Folder", "Folder"),
                ("z.md", "Alpha"),
                ("photo.png", "photo.png"),
                ("plain.md", "plain"),
                ("a.md", "Same.md"),
                ("b.md", "Same.md"),
            ]
        );
        tree.cursor = Some("b.md".into());
        let rows = tree.rows.clone();
        tree.set_titles(titles);
        assert!(
            Rc::ptr_eq(&rows, &tree.rows),
            "unchanged titles do not rebuild rows"
        );
        tree.set_titles(Arc::new(HashMap::from([("b.md".into(), "AAA".into())])));
        assert_eq!(
            [tree.rows[1].path.as_str(), tree.rows[2].path.as_str()],
            ["a.md", "b.md"],
            "«a» precedes «AAA» without regard to letter case (#2773)"
        );
        assert_eq!(tree.cursor.as_deref(), Some("b.md"));
        tree.refresh(Path::new("/another-vault"), &entries);
        assert_eq!(
            tree.rows[1].label, "a",
            "titles cannot leak to another vault"
        );
    }
    fn entry(path: &str, kind: EntryKind) -> VaultEntry {
        VaultEntry {
            path: path.into(),
            kind,
        }
    }
    #[test]
    fn scoped_tree_keeps_vault_paths_and_sticky_ancestors_exclude_siblings() {
        use EntryKind::{Directory, Markdown};
        let entries = [
            entry("Music", Directory),
            entry("Music/Areas", Directory),
            entry("Music/Areas/Studio", Directory),
            entry("Music/Areas/Studio/note.md", Markdown),
            entry("Music/Areas/Studio2", Directory),
            entry("Music/Areas/Studio2/other.md", Markdown),
        ];
        let mut tree = Tree::default();
        tree.refresh(Path::new("/vault"), &entries);
        tree.set_subtree("Music", true);
        let original = tree.rows.iter().map(|r| r.path.clone()).collect::<Vec<_>>();
        let rows: Vec<_> = tree.rows.iter().cloned().map(Some).collect();
        let first = tree
            .rows
            .iter()
            .position(|r| r.path == "Music/Areas/Studio2/other.md")
            .unwrap();
        assert_eq!(
            sticky_ancestors(&rows, first)
                .iter()
                .map(|r| r.path.as_str())
                .collect::<Vec<_>>(),
            ["Music", "Music/Areas", "Music/Areas/Studio2"]
        );
        assert!(sticky_ancestors(&rows, 0).is_empty());
        let saved = tree.clone();
        tree.scope_to("Music/Areas/Studio");
        assert_eq!(tree.rows.len(), 1);
        assert_eq!(tree.rows[0].path, "Music/Areas/Studio/note.md");
        assert_eq!(tree.rows[0].depth, 0);
        tree.refresh(Path::new("/vault"), &entries);
        assert_eq!(
            tree.rows.len(),
            1,
            "inventory refresh preserves the selected scope"
        );
        tree = saved;
        assert_eq!(
            tree.rows.iter().map(|r| r.path.clone()).collect::<Vec<_>>(),
            original
        );
    }

    #[test]
    fn folder_index_is_a_direct_child_in_any_case_and_never_guessed() {
        use EntryKind::{Directory, Markdown};
        let entries = [
            entry("Dev", Directory),
            entry("Dev/Areas", Directory),
            entry("Dev/Areas/apertune", Directory),
            entry("Dev/Areas/apertune/@index.md", Markdown),
            entry("Dev/Areas/apertune/specs/@index.md", Markdown),
            entry("Dev/Areas/other", Directory),
            entry("Dev/Areas/other/index.md", Markdown),
            entry("Dev/Areas/twice", Directory),
            entry("Dev/Areas/twice/@index.md", Markdown),
            entry("Dev/Areas/twice/@Index.md", Markdown),
            entry("@Index.md", Markdown),
        ];
        assert_eq!(
            folder_index("Dev/Areas/apertune", &entries),
            FolderIndex::One("Dev/Areas/apertune/@index.md".into())
        );
        // Positive control: a nested index or another name is not this folder's.
        assert_eq!(folder_index("Dev/Areas", &entries), FolderIndex::None);
        assert_eq!(folder_index("Dev/Areas/other", &entries), FolderIndex::None);
        assert_eq!(
            folder_index("Dev/Areas/twice", &entries),
            FolderIndex::Several
        );
        assert_eq!(
            folder_index("", &entries),
            FolderIndex::One("@Index.md".into())
        );
    }

    #[test]
    fn index_rows_lead_their_folder_stay_listed_and_the_chevron_keeps_the_selection() {
        use EntryKind::{Directory, Markdown};
        let entries = [
            entry("Area", Directory),
            entry("Area/Alpha.md", Markdown),
            entry("Area/sub", Directory),
            entry("Area/sub/deep.md", Markdown),
            entry("Area/@index.md", Markdown),
            entry("Area/_draft.md", Markdown),
            entry("Twice", Directory),
            entry("Twice/@index.md", Markdown),
            entry("Twice/@Index.md", Markdown),
            entry("@System", Directory),
            entry("@System/@index.md", Markdown),
        ];
        let mut t = Tree::default();
        t.refresh(Path::new("/v"), &entries);
        // The title would sort it after «Alpha»; the index still leads.
        t.set_note_titles(true);
        t.set_titles(Arc::new(HashMap::from([(
            "Area/@index.md".into(),
            "Zeta".into(),
        )])));
        t.set_expanded("Area", true);
        t.set_expanded("Twice", true);
        assert_eq!(
            paths(&t),
            [
                "Area",
                "Area/@index.md",
                "Area/sub",
                "Area/_draft.md",
                "Area/Alpha.md",
                "Twice"
            ],
            "index first without Show hidden; `_draft` is ordinary and only the ambiguous @ pair stays hidden"
        );
        let index = &t.rows[1];
        assert!(index.index && !index.hidden && index.label == "Zeta");
        assert!(t.rows.iter().filter(|r| r.index).count() == 1);
        assert!(t.is_index_note("Area/@index.md"));
        assert!(!t.is_index_note("Twice/@index.md"), "two spellings: none");
        // Recent and Pinned keep following Show hidden files for it.
        assert!(t.hidden_by_preference("Area/@index.md"));
        assert_eq!(
            t.index_of("Area"),
            FolderIndex::One("Area/@index.md".into())
        );
        assert_eq!(t.index_of("Area/sub"), FolderIndex::None);
        // Revealing the index does not count as a hidden-branch reveal.
        assert_eq!(t.reveal("Area/@index.md"), Some(1));
        assert!(t.revealed_hidden.is_none());
        // With Show hidden on, the index of a hidden folder is still flagged.
        t.set_show_hidden(true);
        t.set_expanded("@System", true);
        let system = t
            .rows
            .iter()
            .find(|r| r.path == "@System/@index.md")
            .unwrap();
        assert!(system.index && system.hidden);
        t.set_show_hidden(false);

        // The chevron: the selection does not follow the toggled folder ...
        t.cursor = Some("Twice".into());
        t.set_expanded("Area/sub", true);
        assert_eq!(t.cursor.as_deref(), Some("Twice"));
        t.set_expanded("Area/sub", false);
        assert_eq!(t.cursor.as_deref(), Some("Twice"));
        // ... unless it would vanish inside the folder being closed.
        t.set_expanded("Area/sub", true);
        t.cursor = Some("Area/sub/deep.md".into());
        t.set_expanded("Area", false);
        assert_eq!(t.cursor.as_deref(), Some("Area"));
        assert_eq!(paths(&t), ["Area", "Twice"]);
        // Notes are not folders.
        t.set_expanded("Area/Alpha.md", true);
        assert_eq!(paths(&t), ["Area", "Twice"]);
    }

    #[test]
    fn invalid_entry_paths_cannot_make_the_root_its_own_child() {
        let valid = [
            entry("notes", EntryKind::Directory),
            entry("notes/a.md", EntryKind::Markdown),
        ];
        let mut tree = Tree::default();
        // Each of these made "" an ancestor or child of itself (#922).
        for bad in ["", "/x.md", "notes//b.md", "./c.md", "notes/../d.md"] {
            let mut entries = valid.to_vec();
            entries.push(entry(bad, EntryKind::Markdown));
            tree.refresh(Path::new("/vault"), &entries);
            assert!(!tree.kinds.contains_key(""), "{bad:?}");
            assert!(
                tree.children
                    .values()
                    .flatten()
                    .all(|child| !child.path.is_empty()),
                "{bad:?}"
            );
            tree.expanded.insert("notes".into());
            tree.flatten();
            let paths: Vec<_> = tree.rows.iter().map(|row| row.path.as_str()).collect();
            assert_eq!(paths, ["notes", "notes/a.md"], "{bad:?}");
        }
        // Positive control: the same shape without the bad entry is shown.
        tree.refresh(Path::new("/vault"), &valid);
        tree.expanded.insert("notes".into());
        tree.flatten();
        assert_eq!(tree.rows.len(), 2);
    }

    #[test]
    fn a_listing_built_by_a_worker_gives_the_same_tree() {
        use EntryKind::*;
        let mut vault = okilum_core::Vault::from_note_paths([
            "b/Zeta.md".to_owned(),
            "b/alpha.md".into(),
            "b/@index.md".into(),
            "a.md".into(),
        ]);
        vault.entries = vec![
            entry("b", Directory),
            entry("b/Zeta.md", Markdown),
            entry("b/alpha.md", Markdown),
            entry("b/@index.md", Markdown),
            entry("a.md", Markdown),
        ];
        for note_titles in [false, true] {
            let rows = |listing| {
                let mut tree = Tree::default();
                tree.set_note_titles(note_titles);
                tree.refresh_from_vault(Path::new("/vault"), &vault, listing);
                tree.toggle("b");
                tree.rows
                    .iter()
                    .map(|row| (row.path.clone(), row.label.clone(), row.depth))
                    .collect::<Vec<_>>()
            };
            let expected = rows(None);
            assert_eq!(expected.len(), 5);
            assert_eq!(rows(Some(Listing::new(&vault.entries))), expected);
        }
    }

    #[test]
    fn flatten_visits_a_repeated_path_once() {
        let mut tree = Tree::default();
        let note = entry("a.md", EntryKind::Markdown);
        tree.refresh(Path::new("/vault"), &[note.clone(), note]);
        let paths: Vec<_> = tree.rows.iter().map(|row| row.path.as_str()).collect();
        assert_eq!(paths, ["a.md"]);
    }

    #[test]
    fn windows_vault_paths_tree_creation_publishes_canonical_ancestry() {
        let mut tree = Tree::default();
        tree.refresh(Path::new("/vault"), &[]);
        let parent = Path::new("Dev").join("Projects").join("okilum-qa");
        let folder = parent.join("win-qa-folder");
        tree.entry_created(folder.to_str().unwrap(), EntryKind::Directory);
        let note = folder.join("win-qa-b.md");
        tree.entry_created(note.to_str().unwrap(), EntryKind::Markdown);
        assert!(tree
            .reveal("Dev/Projects/okilum-qa/win-qa-folder/win-qa-b.md")
            .is_some());
        assert!(tree.kinds.keys().all(|path| !path.contains('\\')));
        assert_eq!(
            tree.children["Dev/Projects/okilum-qa"][0].path,
            "Dev/Projects/okilum-qa/win-qa-folder"
        );
        assert_eq!(
            tree.children["Dev/Projects/okilum-qa/win-qa-folder"][0].path,
            "Dev/Projects/okilum-qa/win-qa-folder/win-qa-b.md"
        );
        assert_eq!(tree.rows.last().unwrap().label, "win-qa-b");
    }
    #[test]
    fn hierarchy_reveal_keyboard_refresh_and_root_isolation() {
        use EntryKind::*;
        let entries = vec![
            entry("Dev", Directory),
            entry("Dev/Areas", Directory),
            entry("Dev/Areas/Заметка.md", Markdown),
            entry("Empty", Directory),
            entry("Заметка.md", Markdown),
            entry("Dev/pic.png", Attachment),
        ];
        let mut t = Tree::default();
        t.refresh(Path::new("/a"), &entries);
        assert_eq!(t.rows.len(), 3);
        assert_eq!(t.reveal("Dev/Areas/Заметка.md"), Some(2));
        t.left();
        assert_eq!(t.cursor.as_deref(), Some("Dev/Areas"));
        t.left();
        assert!(!t.rows.iter().any(|r| r.path == "Dev/Areas/Заметка.md"));
        t.right();
        t.right();
        assert_eq!(t.cursor.as_deref(), Some("Dev/Areas/Заметка.md"));
        t.refresh(Path::new("/a"), &entries[..2]);
        assert!(t.cursor.is_none());
        t.refresh(Path::new("/b"), &entries);
        assert_eq!(t.rows.len(), 3);
        assert!(t.cursor.is_none());
        assert!(t.reveal("missing.md").is_none());
        assert!(t.reveal("Заметка.md").is_some());
    }
    #[test]
    fn system_folders_hidden_and_archive_marked() {
        use EntryKind::*;
        let entries = vec![
            entry("@Assets", Directory),
            entry("@Assets/logo.png", Attachment),
            entry("Work", Directory),
            entry("Work/4 Archive", Directory),
            entry("Work/4 Archive/old.md", Markdown),
            entry("Work/Projects", Directory),
            entry("Work/Projects/plan.md", Markdown),
        ];
        let mut t = Tree::default();
        t.refresh(Path::new("/v"), &entries);
        // Positive control: the visible root exists; the system folder does not.
        assert_eq!(
            t.rows.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
            ["Work"]
        );
        t.toggle("Work");
        let archive = t.rows.iter().find(|r| r.path == "Work/4 Archive").unwrap();
        assert!(archive.archived && !archive.expanded);
        assert!(
            !t.rows
                .iter()
                .find(|r| r.path == "Work/Projects")
                .unwrap()
                .archived
        );
    }

    #[test]
    fn json2787_underscore_data_files_are_visible_and_not_muted() {
        use EntryKind::*;
        let entries = [
            entry("__test2.json", Attachment),
            entry("_some1.txt", Attachment),
            entry("test1.json", Attachment),
            entry("some2.txt", Attachment),
            entry("_private.md", Markdown),
            entry("@System", Directory),
            entry("@System/_nested.json", Attachment),
            entry(".private.json", Attachment),
        ];
        let mut tree = Tree::default();
        tree.refresh(Path::new("/synthetic"), &entries);
        for name in [
            "__test2.json",
            "_some1.txt",
            "test1.json",
            "some2.txt",
            "_private.md",
        ] {
            let row = tree.rows.iter().find(|row| row.path == name).expect(name);
            assert!(!row.hidden, "{name}");
            assert!(!tree.hidden_by_preference(name));
            assert!(tree.reveal(name).is_some());
        }
        for name in ["@System", "@System/_nested.json", ".private.json"] {
            assert!(tree.hidden_by_preference(name), "{name}");
        }
        tree.set_show_hidden(true);
        assert!(tree
            .rows
            .iter()
            .any(|row| row.path == "_private.md" && !row.hidden));
        assert!(tree
            .rows
            .iter()
            .any(|row| row.path == "__test2.json" && !row.hidden));
    }

    #[test]
    fn hidden_notes_reveal_temporarily_and_never_select_a_neighbour() {
        use EntryKind::*;
        let entries = vec![
            entry("Life", Directory),
            entry("Life/plan.md", Markdown),
            entry("@AgentContract.md", Markdown),
            entry("@System", Directory),
            entry("@System/tool.md", Markdown),
        ];
        let mut t = Tree::default();
        t.refresh(Path::new("/v"), &entries);
        let paths = |t: &Tree| t.rows.iter().map(|r| r.path.clone()).collect::<Vec<_>>();
        assert_eq!(
            paths(&t),
            ["Life"],
            "positive control: hidden items start hidden"
        );
        // Navigating to a hidden root note shows it (marked) and selects it,
        // never the neighbouring folder.
        assert_eq!(t.reveal("@AgentContract.md"), Some(1));
        assert_eq!(t.cursor.as_deref(), Some("@AgentContract.md"));
        assert!(t.rows[1].hidden);
        // A hidden folder's branch opens for a nested hidden note.
        assert!(t.reveal("@System/tool.md").is_some());
        assert!(paths(&t).contains(&"@System".to_string()));
        assert!(
            !paths(&t).contains(&"@AgentContract.md".to_string()),
            "earlier reveal gone"
        );
        // Moving to a visible note hides the branch again.
        assert!(t.reveal("Life/plan.md").is_some());
        assert!(!paths(&t).iter().any(|p| p.starts_with('@')));
        // An unknown note selects nothing.
        assert!(t.reveal("missing.md").is_none());
        assert_eq!(t.cursor, None);
        // Show hidden files lists them all.
        t.set_show_hidden(true);
        assert!(paths(&t).contains(&"@AgentContract.md".to_string()));
        assert!(paths(&t).contains(&"@System".to_string()));
    }

    #[test]
    fn hidden_by_preference_matches_tree_visibility() {
        use EntryKind::*;
        let entries = [
            entry("Life", Directory),
            entry("Life/plan.md", Markdown),
            entry(".dot.md", Markdown),
            entry("@System", Directory),
            entry("@System/tool.md", Markdown),
            entry("@Assets", Directory),
            entry("@Assets/Templates", Directory),
            entry("@Assets/Templates/Daily.md", Markdown),
        ];
        let mut t = Tree::default();
        t.refresh(Path::new("/vault"), &entries);
        for path in ["Life", "@System", "@Assets"] {
            t.toggle(path);
        }
        t.toggle("@Assets/Templates");
        let rows = paths(&t);
        for e in &entries {
            assert_eq!(
                t.hidden_by_preference(&e.path),
                !rows.contains(&e.path.as_str()),
                "{} must match the tree",
                e.path
            );
        }
        assert!(t.hidden_by_preference(".dot.md"));
        assert!(t.hidden_by_preference("@System/tool.md"));
        assert!(t.hidden_by_preference("@Assets/Templates/Daily.md"));
        // A navigation reveal is tree-only and does not unhide sections.
        t.reveal("@System/tool.md");
        assert!(t.hidden_by_preference("@System/tool.md"));
        t.set_show_hidden(true);
        assert!(!entries.iter().any(|e| t.hidden_by_preference(&e.path)));
    }

    #[test]
    fn agent_visibility_uses_exact_shared_names_and_preserves_explicit_access() {
        use EntryKind::*;
        let agents = [
            "AGENTS.md",
            "CLAUDE.md",
            "GEMINI.md",
            "SKILL.md",
            "CONTEXT.md",
            "ANTIGRAVITY.md",
        ];
        let ordinary = [
            "agent.md",
            "agents.md",
            "my-AGENTS.md",
            "AGENTS.md.bak",
            "Agent notes.md",
        ];
        let mut entries = vec![
            entry("Project", Directory),
            entry("AGENTS.md", Directory),
            entry("AGENTS.md/ordinary.md", Markdown),
        ];
        for name in agents.into_iter().chain(ordinary) {
            entries.push(entry(&format!("Project/{name}"), Markdown));
        }
        let mut tree = Tree::default();
        tree.refresh(Path::new("/vault"), &entries);
        tree.set_subtree("Project", true);
        tree.set_subtree("AGENTS.md", true);
        for name in agents {
            let path = format!("Project/{name}");
            assert!(
                tree.can_reveal(&path),
                "classification must retain inventory access"
            );
            assert!(tree.hidden_by_preference(&path));
            assert!(!tree.rows.iter().any(|row| row.path == path));
        }
        for name in ordinary {
            assert!(tree
                .rows
                .iter()
                .any(|row| row.path == format!("Project/{name}")));
        }
        assert!(
            tree.rows
                .iter()
                .any(|row| row.path == "AGENTS.md/ordinary.md"),
            "a directory with that name is not an instruction file"
        );
        tree.reveal("Project/AGENTS.md");
        assert!(tree
            .rows
            .iter()
            .any(|row| row.path == "Project/AGENTS.md" && row.hidden));
        tree.reveal("Project/agent.md");
        assert!(!tree.rows.iter().any(|row| row.path == "Project/AGENTS.md"));
        let expanded = tree.expanded_paths().clone();
        tree.set_show_hidden(true);
        for name in agents {
            assert!(tree
                .rows
                .iter()
                .any(|row| row.path == format!("Project/{name}")));
        }
        tree.set_show_hidden(false);
        assert_eq!(tree.expanded_paths(), &expanded);
        assert!(agents.into_iter().all(|name| !tree
            .rows
            .iter()
            .any(|row| row.path == format!("Project/{name}"))));
    }

    #[test]
    fn partial_note_inventory_reveals_known_ancestry_without_io() {
        let vault = okilum_core::Vault::from_note_paths(["A/B/known.md".to_string()]);
        let mut tree = Tree::default();
        tree.refresh(Path::new("/partial"), &vault.entries);
        assert_eq!(tree.reveal("A/B/known.md"), Some(2));
        assert!(tree.reveal("A/B/unknown.md").is_none());
    }

    #[test]
    fn five_thousand_paths_have_no_flat_cap_and_only_expanded_rows() {
        use EntryKind::*;
        let mut entries = vec![
            entry("Projects", Directory),
            entry("Projects/deep", Directory),
        ];
        entries.extend((0..5000).map(|i| entry(&format!("Projects/deep/{i:04}.md"), Markdown)));
        let mut t = Tree::default();
        t.refresh(Path::new("/vault"), &entries);
        assert_eq!(t.rows.len(), 1);
        assert_eq!(t.reveal("Projects/deep/4999.md"), Some(5001));
        t.step(-4999);
        assert_eq!(t.cursor.as_deref(), Some("Projects/deep/0000.md"));
        t.toggle("Projects");
        assert_eq!(t.rows.len(), 1);
    }

    fn nested() -> Tree {
        use EntryKind::*;
        let entries = vec![
            entry("A", Directory),
            entry("A/B", Directory),
            entry("A/B/C", Directory),
            entry("A/B/C/deep.md", Markdown),
            entry("A/B/b.md", Markdown),
            entry("A/@sys", Directory),
            entry("A/@sys/x.md", Markdown),
            entry("AB", Directory),
            entry("AB/other.md", Markdown),
            entry("Z", Directory),
            entry("Z/z.md", Markdown),
        ];
        let mut t = Tree::default();
        t.refresh(Path::new("/v"), &entries);
        t
    }

    fn paths(t: &Tree) -> Vec<&str> {
        t.rows.iter().map(|r| r.path.as_str()).collect()
    }

    #[test]
    fn subtree_expand_and_collapse_stay_inside_the_folder() {
        let mut t = nested();
        t.set_subtree("A", true);
        assert_eq!(
            paths(&t),
            ["A", "A/B", "A/B/C", "A/B/C/deep.md", "A/B/b.md", "AB", "Z"],
            "`AB` shares the prefix but is not inside `A`; `@sys` stays hidden"
        );
        t.cursor = Some("A/B/C/deep.md".into());
        t.set_subtree("A", false);
        assert_eq!(paths(&t), ["A", "AB", "Z"]);
        assert_eq!(t.cursor.as_deref(), Some("A"), "cursor lands on the folder");
        // Collapsed recursively: reopening only `A` shows its direct children.
        t.toggle("A");
        assert_eq!(paths(&t), ["A", "A/B", "AB", "Z"]);
        // Notes are not folders: nothing happens.
        t.set_subtree("Z/z.md", true);
        assert_eq!(paths(&t), ["A", "A/B", "AB", "Z"]);
    }

    #[test]
    fn collapse_all_and_focus_current() {
        let mut t = nested();
        t.set_subtree("A", true);
        t.toggle("Z");
        t.collapse_all();
        assert_eq!(paths(&t), ["A", "AB", "Z"]);
        t.toggle("Z");
        t.set_subtree("A", true);
        assert_eq!(t.focus("A/B/b.md"), Some(3));
        assert_eq!(paths(&t), ["A", "A/B", "A/B/C", "A/B/b.md", "AB", "Z"]);
        assert_eq!(t.cursor.as_deref(), Some("A/B/b.md"));
        assert_eq!(t.cursor_folder().as_deref(), Some("A/B"));
    }

    #[test]
    fn large_subtree_expands_in_one_pass() {
        use EntryKind::*;
        let mut entries = vec![entry("Big", Directory)];
        for d in 0..2500 {
            entries.push(entry(&format!("Big/{d:04}"), Directory));
            for n in 0..20 {
                entries.push(entry(&format!("Big/{d:04}/{n:02}.md"), Markdown));
            }
        }
        let mut t = Tree::default();
        t.refresh(Path::new("/v"), &entries);
        let started = std::time::Instant::now();
        t.set_subtree("Big", true);
        let expanded = started.elapsed();
        assert_eq!(t.rows.len(), 1 + 2500 * 21);
        let started = std::time::Instant::now();
        t.set_subtree("Big", false);
        diagnostic_error!(
            "52 501-row subtree: expand {expanded:?}, collapse {:?}",
            started.elapsed()
        );
        assert_eq!(t.rows.len(), 1);
    }
}

#[cfg(test)]
mod preimage_visibility_tests {
    use super::*;
    #[test]
    fn windows_history_tree_hides_native_preimages_even_when_hidden_files_are_enabled() {
        let mut tree = Tree::default();
        let preimage = "nested/.okilum-save-7d7d7698-4f47-4a9f-9a7b-2bb5e01f3718.previous";
        let mut entries = vec![
            VaultEntry {
                path: "nested".into(),
                kind: EntryKind::Directory,
            },
            VaultEntry {
                path: "nested/Visible.md".into(),
                kind: EntryKind::Markdown,
            },
            VaultEntry {
                path: preimage.into(),
                kind: EntryKind::Attachment,
            },
            VaultEntry {
                path: "nested/.ordinary.md".into(),
                kind: EntryKind::Markdown,
            },
        ];
        let service_names = [
            ".okilum-save-icf3uR",
            ".okilum-save-legacy.md",
            ".okilum-save-proposed.prepared",
            ".okilum-save-user.previous",
        ];
        entries.extend(service_names.into_iter().map(|name| VaultEntry {
            path: format!("nested/{name}"),
            kind: EntryKind::Attachment,
        }));
        tree.refresh(Path::new("vault"), &entries);
        tree.set_show_hidden(true);
        tree.set_subtree("nested", true);
        assert!(tree.rows.iter().any(|row| row.path == "nested/Visible.md"));
        assert!(tree
            .rows
            .iter()
            .any(|row| row.path == "nested/.ordinary.md"));
        for name in service_names {
            let path = format!("nested/{name}");
            assert!(!tree.kinds.contains_key(&path));
            assert!(tree.reveal(&path).is_none());
        }
        assert!(!tree.rows.iter().any(|row| row.path == preimage));
        assert!(tree.reveal(preimage).is_none());
        assert!(!tree.kinds.contains_key(preimage));
    }
}
