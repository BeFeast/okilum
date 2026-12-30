//! Sidebar tree row list assembly below the app crate (epic #3241).
use crate::reader_sidebar_actions::SideItem;
use gpui::Entity;
use gpui_component::input::InputState;
use okilum_shell_kit::reader_sidebar::tree_chrome::creation_destination;
use okilum_shell_kit::reader_tree::Row;

#[cfg(any(unix, windows))]
pub struct SidebarCreation<'a> {
    pub folder: &'a str,
    pub directory: bool,
    pub input: Entity<InputState>,
    pub templates: Option<&'a okilum_core::note_templates::Catalog>,
    pub selected_template: Option<&'a str>,
}

#[cfg(any(unix, windows))]
fn append_creation_rows(
    items: &mut Vec<SideItem>,
    create: &SidebarCreation<'_>,
    depth: usize,
    scope: &str,
) {
    items.push(SideItem::Create(
        create.input.clone(),
        depth,
        create.directory,
    ));
    items.push(SideItem::CreateOptions(
        depth,
        create.directory,
        create
            .templates
            .map(|c| c.files.clone())
            .unwrap_or_default(),
        create.selected_template.map(str::to_owned),
        creation_destination(scope, create.folder),
    ));
}

#[cfg(any(unix, windows))]
pub struct SidebarRename<'a> {
    pub in_header: bool,
    pub path: &'a str,
    pub input: Entity<InputState>,
    pub error: Option<&'a str>,
}

pub struct SidebarTreeItemsInput<'a> {
    pub tree_rows: &'a [Row],
    pub hints: bool,
    pub draft_title: Option<&'a String>,
    pub authoritative_draft_path: Option<&'a str>,
    #[cfg(any(unix, windows))]
    pub scope: &'a str,
    #[cfg(any(unix, windows))]
    pub creation: Option<SidebarCreation<'a>>,
    #[cfg(any(unix, windows))]
    pub renaming: Option<SidebarRename<'a>>,
}

pub fn build_sidebar_tree_items(input: SidebarTreeItemsInput<'_>) -> Vec<SideItem> {
    let mut items = Vec::new();
    #[cfg(any(unix, windows))]
    if let Some(create) = input
        .creation
        .as_ref()
        .filter(|c| c.folder.is_empty() || c.folder == input.scope)
    {
        append_creation_rows(&mut items, create, 0, input.scope);
    }
    if input.hints && input.tree_rows.is_empty() {
        items.push(SideItem::Empty("Notes and folders appear here."));
    }
    for row in input.tree_rows.iter() {
        #[cfg(any(unix, windows))]
        if let Some(rename) = input
            .renaming
            .as_ref()
            .filter(|r| !r.in_header && r.path == row.path)
        {
            items.push(SideItem::Rename(
                rename.input.clone(),
                row.depth,
                row.kind == okilum_core::vault::EntryKind::Directory,
            ));
            if let Some(error) = rename.error {
                let mut line = String::new();
                for word in error.split_whitespace() {
                    if !line.is_empty() && line.chars().count() + word.chars().count() + 1 > 28 {
                        items.push(SideItem::CreateError(std::mem::take(&mut line), row.depth));
                    }
                    if !line.is_empty() {
                        line.push(' ');
                    }
                    line.push_str(word);
                }
                if !line.is_empty() {
                    items.push(SideItem::CreateError(line, row.depth));
                }
            }
            continue;
        }
        let mut row_item = row.clone();
        if let Some(title) = input.draft_title.filter(|_| {
            input
                .authoritative_draft_path
                .is_some_and(|path| path == row.path.as_str())
        }) {
            row_item.label.clone_from(title);
        }
        items.push(SideItem::Tree(row_item));
        #[cfg(any(unix, windows))]
        if let Some(create) = input.creation.as_ref().filter(|c| c.folder == row.path) {
            append_creation_rows(&mut items, create, row.depth + 1, input.scope);
        }
    }
    items
}
