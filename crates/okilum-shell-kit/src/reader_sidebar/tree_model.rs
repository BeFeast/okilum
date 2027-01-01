use super::{LeftMode, Section, State};
use crate::reader_layout::{DockPanelId, Panel, Panels};
use crate::reader_tree::{self, FolderIndex, Listing, Row, Tree};
use crate::tree_typeahead::{self, Typeahead};
use okilum_core::vault::{self, EntryKind, VaultEntry};
use okilum_core::Vault;
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::Instant;

#[derive(Clone, Copy, PartialEq)]
pub enum TreeKey {
    Down,
    Up,
    Right,
    Left,
    Open,
    ExpandSubtree,
    CollapseSubtree,
}

pub struct KeyOutcome {
    pub activate: Option<Row>,
    pub follow_preview: bool,
    pub load_folder: Option<String>,
}

pub fn apply_key(tree: &mut Tree, key: TreeKey) -> KeyOutcome {
    tree.clear_selection();
    let previous_cursor = tree.cursor.clone();
    let load_folder = matches!(key, TreeKey::Right | TreeKey::ExpandSubtree)
        .then(|| tree.cursor_folder())
        .flatten();
    let mut activate = None;
    match key {
        TreeKey::Down => tree.step(1),
        TreeKey::Up => tree.step(-1),
        TreeKey::Right => tree.right(),
        TreeKey::Left => tree.left(),
        TreeKey::ExpandSubtree | TreeKey::CollapseSubtree => {
            if let Some(folder) = tree.cursor_folder() {
                select_subtree(tree, &folder, key == TreeKey::ExpandSubtree);
            }
        }
        TreeKey::Open => activate = tree.cursor_index().map(|index| tree.rows[index].clone()),
    }
    KeyOutcome {
        activate,
        follow_preview: key != TreeKey::Open && tree.cursor != previous_cursor,
        load_folder,
    }
}

pub fn select_subtree(tree: &mut Tree, folder: &str, expand: bool) {
    tree.cursor = Some(folder.to_owned());
    tree.set_subtree(folder, expand);
}

pub fn cursor_is_single_attachment(tree: &Tree) -> bool {
    tree.selected_paths().len() <= 1
        && tree
            .cursor_index()
            .is_some_and(|index| tree.rows[index].kind == EntryKind::Attachment)
}

pub fn select_by_prefix(
    tree: &mut Tree,
    typeahead: &mut Typeahead,
    text: &str,
    now: Instant,
) -> Option<usize> {
    let (prefix, advance) = typeahead.push(text, now)?;
    let index = tree_typeahead::find_tree_match(&tree.rows, tree.cursor_index(), prefix, advance)?;
    tree.clear_selection();
    tree.cursor = Some(tree.rows[index].path.clone());
    Some(index)
}

#[derive(Debug, PartialEq, Eq)]
pub enum RowClick {
    FocusSelection,
    ToggleSubtree,
    SelectFolder,
    Activate,
    Ignore,
}

pub fn click_row(
    tree: &mut Tree,
    row: &Row,
    directory: bool,
    control_or_platform: bool,
    shift: bool,
    alt_deep: bool,
    click_count: usize,
) -> RowClick {
    tree.select_click(&row.path, control_or_platform, shift);
    if control_or_platform || shift {
        RowClick::FocusSelection
    } else if alt_deep {
        RowClick::ToggleSubtree
    } else if directory {
        match click_count {
            1 => RowClick::SelectFolder,
            2 => RowClick::Activate,
            _ => RowClick::Ignore,
        }
    } else {
        RowClick::Activate
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum FolderActivation {
    Collapse,
    Expand(FolderIndex),
}

pub fn folder_activation(tree: &Tree, row: &Row, entries: &[VaultEntry]) -> FolderActivation {
    let expanded = tree
        .rows
        .iter()
        .find(|current| current.path == row.path)
        .map_or(row.expanded, |current| current.expanded);
    if expanded {
        FolderActivation::Collapse
    } else {
        FolderActivation::Expand(reader_tree::folder_index(&row.path, entries))
    }
}

pub fn clear_collapsed_index(index_entry: &mut Option<String>, folder: &str) {
    if index_entry.as_deref().is_some_and(|entry| {
        entry
            .strip_prefix(folder)
            .is_some_and(|suffix| suffix.starts_with('/'))
    }) {
        *index_entry = None;
    }
}

/// The folder row represents its index unless the index row was opened explicitly
/// or the folder is the current scope and has no row of its own (#1512).
pub fn index_folder(tree: &Tree, note: &str, index_entry: Option<&str>) -> Option<String> {
    if index_entry == Some(note) {
        return None;
    }
    let (folder, _) = note.rsplit_once('/')?;
    (folder != tree.scope() && tree.is_index_note(note)).then(|| folder.to_owned())
}

pub fn select_index_folder(
    tree: &mut Tree,
    note: &str,
    index_entry: Option<&str>,
    revealed_index: Option<usize>,
) -> Option<usize> {
    match (revealed_index, index_folder(tree, note, index_entry)) {
        (Some(_), Some(folder)) => {
            tree.cursor = Some(folder);
            tree.cursor_index()
        }
        _ => revealed_index,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum SyncSelection<'a> {
    Unchanged,
    FollowOpenNote,
    Reveal(&'a str),
}

pub fn sync_selection<'a>(
    opened: &'a str,
    creating_in: Option<&'a str>,
    renaming: Option<&'a str>,
    revealed: &str,
    index_entry: &mut Option<String>,
) -> SyncSelection<'a> {
    let selected = renaming.or(creating_in).unwrap_or(opened);
    if selected == revealed {
        return SyncSelection::Unchanged;
    }
    if index_entry
        .as_deref()
        .is_some_and(|entry| entry == revealed && entry != opened)
    {
        *index_entry = None;
    }
    if selected == opened && renaming.is_none() {
        SyncSelection::FollowOpenNote
    } else {
        SyncSelection::Reveal(selected)
    }
}

pub fn enter_tree(sidebar: &mut State, panels: &mut Panels, reveal_auto_hidden: bool) -> bool {
    sidebar.left_mode = LeftMode::Tree;
    sidebar.files_revealed = true;
    panels.open(Panel::Notes);
    if reveal_auto_hidden && panels.auto_hide_left {
        panels.reveal_panel(DockPanelId::Vault);
    }
    sidebar.collapsed.remove(&Section::Folders)
}

pub fn folder_link_notice(tree: &Tree, vault: &Vault, path: &str) -> Option<&'static str> {
    const HIDDEN: &str = "This folder is hidden from the tree.";
    if tree.hidden_by_preference(path) {
        Some(HIDDEN)
    } else if tree.contains(path) || vault.nested_boundary(path).is_some() {
        None
    } else if vault::service_path(Path::new(path)) || okilum_core::vault_conventions::hidden(path) {
        Some(HIDDEN)
    } else {
        Some("This folder is not in the tree yet.")
    }
}

pub fn nested_reveal_folders(vault: &Vault, path: &str) -> Vec<String> {
    if vault.nested_boundary(path).is_none() {
        return Vec::new();
    }
    let mut folders: Vec<_> = Path::new(path)
        .ancestors()
        .skip(1)
        .map(vault::note_path)
        .take_while(|folder| vault.nested_boundary(folder).is_some())
        .collect();
    folders.reverse();
    folders
}

pub fn refresh_inventory(
    tree: &mut Tree,
    source: &mut Option<Arc<Vault>>,
    listing: &mut Option<(Weak<Vault>, Box<Listing>)>,
    root: &Path,
    vault: &Arc<Vault>,
) -> Option<bool> {
    if source
        .as_ref()
        .is_some_and(|source| Arc::ptr_eq(source, vault))
    {
        return None;
    }
    let same_root = source
        .as_ref()
        .is_some_and(|source| source.root == vault.root);
    let listing = listing.take().and_then(|(source, listing)| {
        std::ptr::eq(source.as_ptr(), Arc::as_ptr(vault)).then_some(*listing)
    });
    tree.refresh_from_vault(root, vault, listing);
    *source = Some(vault.clone());
    Some(same_root)
}

fn same_row_paths(current: &[Row], next: &[Row]) -> bool {
    current
        .iter()
        .map(|row| &row.path)
        .eq(next.iter().map(|row| &row.path))
}

pub fn update_sticky_context(
    sticky: &mut Vec<Row>,
    earlier_roots: &mut Vec<Row>,
    next: (Vec<Row>, Vec<Row>),
) -> bool {
    if same_row_paths(sticky, &next.0) && same_row_paths(earlier_roots, &next.1) {
        return false;
    }
    (*sticky, *earlier_roots) = next;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (Tree, Vec<VaultEntry>) {
        let entries: Vec<_> = [
            ("Folder", EntryKind::Directory),
            ("Folder/@index.md", EntryKind::Markdown),
            ("Folder/Child.md", EntryKind::Markdown),
            ("Picture.png", EntryKind::Attachment),
        ]
        .into_iter()
        .map(|(path, kind)| VaultEntry {
            path: path.into(),
            kind,
        })
        .collect();
        let mut tree = Tree::default();
        tree.refresh(Path::new("vault"), &entries);
        (tree, entries)
    }

    #[test]
    fn keyboard_loads_the_original_folder_before_descending() {
        let (mut tree, _) = fixture();
        tree.set_expanded("Folder", true);
        tree.cursor = Some("Folder".into());
        let outcome = apply_key(&mut tree, TreeKey::Right);
        assert_eq!(outcome.load_folder.as_deref(), Some("Folder"));
        assert!(outcome.follow_preview);
        assert!(outcome.activate.is_none());
        assert_eq!(tree.cursor.as_deref(), Some("Folder/@index.md"));
        let outcome = apply_key(&mut tree, TreeKey::Open);
        assert!(!outcome.follow_preview);
        assert!(outcome.load_folder.is_none());
        assert_eq!(outcome.activate.unwrap().path, "Folder/@index.md");
    }

    #[test]
    fn selection_modifiers_take_precedence_over_activation() {
        let (mut tree, _) = fixture();
        let folder = tree
            .rows
            .iter()
            .find(|row| row.path == "Folder")
            .unwrap()
            .clone();
        assert_eq!(
            click_row(&mut tree, &folder, true, false, false, false, 1),
            RowClick::SelectFolder
        );
        assert_eq!(
            click_row(&mut tree, &folder, true, false, false, false, 2),
            RowClick::Activate
        );
        assert_eq!(
            click_row(&mut tree, &folder, true, false, false, true, 2),
            RowClick::ToggleSubtree
        );
        let picture = tree
            .rows
            .iter()
            .find(|row| row.path == "Picture.png")
            .unwrap()
            .clone();
        assert_eq!(
            click_row(&mut tree, &picture, false, true, false, true, 2),
            RowClick::FocusSelection
        );
        assert_eq!(tree.selected_paths(), ["Folder", "Picture.png"]);
        assert!(!cursor_is_single_attachment(&tree));
        assert_eq!(
            click_row(&mut tree, &picture, false, false, false, false, 1),
            RowClick::Activate
        );
        assert!(cursor_is_single_attachment(&tree));
        let mut typeahead = Typeahead::default();
        let index = select_by_prefix(&mut tree, &mut typeahead, "f", Instant::now()).unwrap();
        assert_eq!(tree.rows[index].path, "Folder");
        assert_eq!(tree.selected_paths(), ["Folder"]);
    }

    #[test]
    fn folder_activation_uses_live_expansion_and_refuses_ambiguous_indexes() {
        let (mut tree, mut entries) = fixture();
        tree.set_expanded("Folder", false);
        let folder = tree
            .rows
            .iter()
            .find(|row| row.path == "Folder")
            .unwrap()
            .clone();
        assert_eq!(
            folder_activation(&tree, &folder, &entries),
            FolderActivation::Expand(FolderIndex::One("Folder/@index.md".into()))
        );
        entries.push(VaultEntry {
            path: "Folder/@INDEX.md".into(),
            kind: EntryKind::Markdown,
        });
        assert_eq!(
            folder_activation(&tree, &folder, &entries),
            FolderActivation::Expand(FolderIndex::Several)
        );
        tree.set_expanded("Folder", true);
        assert_eq!(
            folder_activation(&tree, &folder, &entries),
            FolderActivation::Collapse
        );
        let mut index_entry = Some("Folder sibling/@index.md".into());
        clear_collapsed_index(&mut index_entry, "Folder");
        assert!(index_entry.is_some());
        index_entry = Some("Folder/@index.md".into());
        clear_collapsed_index(&mut index_entry, "Folder");
        assert_eq!(index_entry, None);
    }

    #[test]
    fn direct_index_and_inline_rename_keep_their_own_rows() {
        let (mut tree, _) = fixture();
        let note = "Folder/@index.md";
        let index = tree.reveal(note);
        assert_eq!(
            select_index_folder(&mut tree, note, Some(note), index),
            index
        );
        assert_eq!(tree.cursor.as_deref(), Some(note));
        let folder_index = select_index_folder(&mut tree, note, None, index).unwrap();
        assert_eq!(tree.rows[folder_index].path, "Folder");
        let mut direct = Some(note.into());
        assert_eq!(
            sync_selection(note, Some("Folder"), Some(note), "Folder", &mut direct),
            SyncSelection::Reveal(note)
        );
        assert_eq!(direct.as_deref(), Some(note));
        assert_eq!(
            sync_selection("Folder/Child.md", None, None, note, &mut direct),
            SyncSelection::FollowOpenNote
        );
        assert_eq!(direct, None);
    }

    #[test]
    fn entering_tree_only_reveals_auto_hidden_panel_when_requested() {
        let mut sidebar = State::default();
        sidebar.collapsed.insert(Section::Folders);
        let mut panels = Panels {
            auto_hide_left: true,
            ..Panels::default()
        };
        assert!(enter_tree(&mut sidebar, &mut panels, false));
        assert!(sidebar.files_revealed);
        assert_eq!(panels.revealed_left, None);
        assert!(!enter_tree(&mut sidebar, &mut panels, true));
        assert_eq!(panels.revealed_left, Some(DockPanelId::Vault));
    }
}
