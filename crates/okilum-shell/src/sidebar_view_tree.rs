//! Virtual sidebar from a vault-authored tree or the built-in domain list.
use super::*;
use gpui_component::menu::{ContextMenuExt as _, PopupMenuItem};
use okilum_core::{
    records::{areas, Projection},
    vault::warm::Snapshot,
    vault_descriptor::Layout,
    view,
};
use reader_sidebar::LeftMode;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub(super) type Published = Option<Result<Arc<Tree>, String>>;

#[derive(Serialize, Deserialize)]
pub(super) struct Tree {
    rows: Vec<Row>,
    template: Option<String>,
    notice: Option<String>,
    inbox_count: usize,
}

#[derive(Serialize, Deserialize)]
struct Row {
    label: String,
    depth: usize,
    target: Target,
}

#[derive(Serialize, Deserialize)]
enum Target {
    Branch {
        key: String,
        count: Option<usize>,
        end: usize,
        bindings: Option<reader_view_query::Bindings>,
        home: Option<String>,
        initially_expanded: bool,
    },
    Note(String),
    /// A file that is not a note: it opens in the file preview.
    File(String),
}

const CACHE_FILE: &str = "reader-areas-v1.json";
const MAX_CACHE_BYTES: u64 = 16 * 1024 * 1024;

pub(super) fn load_cached(dir: &Path, root: &Path) -> Option<Arc<Tree>> {
    let file = std::fs::File::open(dir.join(CACHE_FILE)).ok()?;
    if file.metadata().ok()?.len() > MAX_CACHE_BYTES {
        return None;
    }
    reader_cache::validate_external_cache(dir, root).ok()?;
    let (owner, tree): (PathBuf, Tree) =
        serde_json::from_reader(std::io::BufReader::new(file)).ok()?;
    (owner == root
        && tree
            .rows
            .iter()
            .enumerate()
            .all(|(index, row)| match &row.target {
                Target::Branch { end, .. } => index < *end && *end <= tree.rows.len(),
                _ => true,
            }))
    .then(|| Arc::new(tree))
}

pub(super) fn save_cached(dir: &Path, root: &Path, tree: Option<&Tree>) -> anyhow::Result<()> {
    reader_cache::validate_external_cache(dir, root)?;
    let path = dir.join(CACHE_FILE);
    if let Some(tree) = tree {
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        let mut writer = std::io::BufWriter::new(file.as_file_mut());
        serde_json::to_writer(&mut writer, &(root, tree))?;
        // BufWriter::drop ignores flush errors (e.g. ENOSPC); never persist a truncated cache.
        std::io::Write::flush(&mut writer)?;
        drop(writer);
        if file.as_file().metadata()?.len() <= MAX_CACHE_BYTES {
            file.persist(&path)?;
            return Ok(());
        }
    }
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn build(
    projection: Result<&Projection, &String>,
    vault: &Vault,
    snapshot: &Snapshot,
) -> Published {
    let layout = vault.folders().layout();
    let mut definitions = snapshot
        .source_paths()
        .filter(|path| vault.folders().view_source(path))
        .filter(|path| {
            layout.is_some()
                || projection
                    .as_ref()
                    .is_ok_and(|projection| projection.note(path).is_some())
        })
        .filter_map(|path| view::parse(path, &snapshot.source(path)?).ok())
        .filter(view::ViewDoc::is_sidebar_tree);
    let Some(definition) = definitions.next() else {
        return Some(build_builtin_tree(layout?, vault, projection.ok(), snapshot).map(Arc::new));
    };
    if let Some(other) = definitions.next() {
        return Some(Err(format!(
            "Multiple views define Areas: {} and {}",
            definition.path(),
            other.path()
        )));
    }
    Some(
        projection
            .map_err(String::clone)
            .and_then(|projection| build_tree(&definition, projection, vault, snapshot))
            .map(Arc::new),
    )
}

fn domain_template(vault: &Vault) -> Result<view::ViewDoc, String> {
    let source = view::builtin::domain_source(&vault.root)?;
    view::parse(view::builtin::DOMAIN_PATH, &source).map_err(|findings| findings[0].message.clone())
}

fn build_builtin_tree(
    layout: &Layout,
    vault: &Vault,
    projection: Option<&Projection>,
    snapshot: &Snapshot,
) -> Result<Tree, String> {
    let mut rows = Vec::new();
    append_builtin(
        &mut rows,
        areas::build(layout, vault, projection, |path| snapshot.source(path))?,
        0,
    );
    Ok(Tree {
        rows,
        template: None,
        notice: None,
        inbox_count: vault.inbox_file_count(),
    })
}

fn append_builtin(rows: &mut Vec<Row>, nodes: Vec<areas::Node>, depth: usize) {
    for node in nodes {
        match node {
            areas::Node::Branch {
                key,
                label,
                count,
                home,
                initially_expanded,
                children,
            } => {
                let index = rows.len();
                rows.push(Row {
                    label,
                    depth,
                    target: Target::Branch {
                        key,
                        count,
                        end: 0,
                        bindings: None,
                        home,
                        initially_expanded,
                    },
                });
                append_builtin(rows, children, depth + 1);
                close_branch(rows, index);
            }
            areas::Node::File {
                path,
                label,
                markdown,
            } => {
                let target = if markdown {
                    Target::Note(path)
                } else {
                    Target::File(path)
                };
                rows.push(Row {
                    label,
                    depth,
                    target,
                });
            }
        }
    }
}

fn close_branch(rows: &mut [Row], index: usize) {
    let len = rows.len();
    if let Target::Branch { end, .. } = &mut rows[index].target {
        *end = len;
    }
}

fn build_tree(
    definition: &view::ViewDoc,
    projection: &Projection,
    vault: &Vault,
    snapshot: &Snapshot,
) -> Result<Tree, String> {
    let source = |path: &str| snapshot.source(path);
    let mut context = view::RunContext::new(projection, vault, chrono::Local::now().fixed_offset());
    context.read_source = Some(&source);
    let result = view::run(definition, &context);
    let section = &result.sections[0];
    if let Some(finding) = result.findings.iter().find(|finding| finding.is_error()) {
        return Err(finding.message.clone());
    }
    let nodes = section.nodes.as_deref().ok_or_else(|| {
        section.diagnostics.first().map_or_else(
            || "Areas is unavailable".into(),
            |finding| finding.message.clone(),
        )
    })?;
    let template = section
        .resolve_node_view(vault, definition.path())
        .and_then(|path| {
            let path = path.as_deref().unwrap_or(view::builtin::DOMAIN_PATH);
            if path == view::builtin::DOMAIN_PATH {
                return domain_template(vault);
            }
            let text = projection
                .note(path)
                .filter(|_| vault.folders().view_source(path))
                .and_then(|_| source(path))
                .ok_or_else(|| {
                    format!("Node view '{path}' must be in the vault’s views directory")
                })?;
            view::parse(path, &text).map_err(|findings| findings[0].message.clone())
        });
    let mut tree = Tree {
        rows: Vec::new(),
        inbox_count: vault.inbox_file_count(),
        template: template.as_ref().ok().map(|doc| doc.path().to_owned()),
        notice: template.as_ref().err().cloned().or_else(|| {
            section
                .truncated
                .then(|| "Areas results were truncated".into())
        }),
    };
    append_rows(
        &mut tree.rows,
        nodes,
        section,
        definition.path(),
        template.as_ref().ok(),
        &mut Vec::new(),
    );
    Ok(tree)
}

fn append_rows(
    rows: &mut Vec<Row>,
    nodes: &[view::TreeNode],
    section: &view::Section,
    source: &str,
    template: Option<&view::ViewDoc>,
    branch: &mut Vec<(String, serde_json::Value)>,
) {
    for node in nodes {
        let depth = branch.len();
        branch.push((node.field.clone(), node.value.clone()));
        let key = serde_json::to_string(&(source, &branch)).expect("serializable Areas branch");
        let bindings = template
            .filter(|template| {
                template.path() != view::builtin::DOMAIN_PATH
                    || branch
                        .iter()
                        .any(|(field, value)| field == "area" && !value.is_null())
            })
            .map(|template| reader_view_query::Bindings {
                key: key.clone(),
                label: node.label.clone(),
                args: template.node_args(branch),
            });
        let index = rows.len();
        rows.push(Row {
            label: node.label.clone(),
            depth,
            target: Target::Branch {
                key,
                count: Some(node.count),
                end: 0,
                bindings,
                home: None,
                initially_expanded: false,
            },
        });
        append_rows(rows, &node.children, section, source, template, branch);
        for &index in &node.rows {
            let row = &section.rows[index];
            rows.push(Row {
                label: row
                    .fields
                    .get("title")
                    .and_then(serde_json::Value::as_str)
                    .map_or_else(|| Vault::title_of(&row.path), str::to_owned),
                depth: depth + 1,
                target: Target::Note(row.path.clone()),
            });
        }
        close_branch(rows, index);
        branch.pop();
    }
}

/// Keep only the expanded keys the tree still has (#3499). A tree with a
/// notice (truncated results or a template error) may be partial, so it
/// prunes nothing. Return whether a key was dropped.
fn retain_known_keys(expanded: &mut BTreeSet<String>, tree: &Tree) -> bool {
    if expanded.is_empty() || tree.notice.is_some() {
        return false;
    }
    let known: BTreeSet<&str> = tree
        .rows
        .iter()
        .filter_map(|row| match &row.target {
            Target::Branch { key, .. } => Some(key.as_str()),
            _ => None,
        })
        .collect();
    let before = expanded.len();
    expanded.retain(|key| known.contains(key.as_str()));
    expanded.len() != before
}

impl Reader {
    pub(super) fn areas_tree(&self) -> Option<&Result<Arc<Tree>, String>> {
        match &self.view_query_index {
            Some(index) => index.areas.as_ref(),
            None => self.areas_preview.as_ref(),
        }
    }

    /// Saved Areas expansion is per vault app state; keys whose node is gone
    /// are dropped silently once a complete tree is published (#3499).
    pub(super) fn prune_areas_expanded(&mut self, cx: &mut Context<Self>) {
        let Some(Ok(tree)) = self.areas_tree() else {
            return;
        };
        let tree = tree.clone();
        if retain_known_keys(&mut self.sidebar.areas_expanded, &tree) {
            self.save_sidebar(cx);
        }
    }

    pub(super) fn has_sidebar_layout(&self) -> bool {
        !self.single_file
            && (self.vault.folders().layout().is_some() || self.areas_tree().is_some())
    }

    pub(super) fn left_sidebar_mode(&self) -> LeftMode {
        match self.sidebar.left_mode {
            LeftMode::Areas if self.has_sidebar_layout() => LeftMode::Areas,
            _ => LeftMode::Tree,
        }
    }

    pub(super) fn reveal_note_in_areas(&mut self, cx: &mut Context<Self>) {
        let path = self.selected_file().to_owned();
        self.sidebar.select_left_mode(LeftMode::Areas);
        self.panels.open(reader_layout::Panel::Notes);
        self.areas_unfiled_reveal = Some(path.clone());
        if let Some(Ok(tree)) = self.areas_tree().cloned() {
            if let Some(target) = tree
                .rows
                .iter()
                .position(|row| matches!(&row.target, Target::Note(note) if *note == path))
            {
                self.areas_unfiled_reveal = None;
                for row in &tree.rows[..target] {
                    if let Target::Branch {
                        key,
                        end,
                        initially_expanded,
                        ..
                    } = &row.target
                    {
                        if *end > target {
                            if *initially_expanded {
                                self.sidebar.areas_expanded.remove(key);
                            } else {
                                self.sidebar.areas_expanded.insert(key.clone());
                            }
                        }
                    }
                }
                if let Some(slot) = visible_rows(&tree, &self.sidebar.areas_expanded)
                    .iter()
                    .position(|&(index, _)| index == target)
                {
                    self.areas_scroll
                        .scroll_to_item(slot, ScrollStrategy::Center);
                }
            }
        }
        self.save_sidebar(cx);
        cx.notify();
    }

    pub(super) fn render_areas_navigation(&self, cx: &mut Context<Self>) -> AnyElement {
        let revealed = self
            .areas_unfiled_reveal
            .as_deref()
            .filter(|path| *path == self.selected_file())
            .and_then(|_| self.note_location())
            .and_then(|header| header.layer)
            .map(|layer| {
                let colors = brand::palette(cx);
                v_flex()
                    .mx_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(colors.accent.opacity(0.12))
                    .text_sm()
                    .child(div().text_color(colors.text_muted).child(layer))
                    .child(div().truncate().child(self.pane.current_title.clone()))
            });
        v_flex()
            .size_full()
            .child(okilum_shell_kit::now_feed_widgets::sidebar_link(
                "areas-now",
                LeftMode::Now.label(true),
                self.now_urgent_count(),
                cx.listener(|this, _, window, cx| this.set_left_mode(LeftMode::Now, window, cx)),
            ))
            .child(okilum_shell_kit::now_feed_widgets::sidebar_link(
                "areas-inbox",
                areas::INBOX,
                self.areas_tree()
                    .and_then(|tree| tree.as_ref().ok())
                    .map_or(0, |tree| tree.inbox_count),
                cx.listener(|this, _, window, cx| {
                    let root = this.vault.folders().inbox_root().to_owned();
                    this.reveal_in_tree(&root, window, cx);
                }),
            ))
            .children(revealed)
            .child(div().flex_1().min_h_0().child(self.render_areas_tree(cx)))
            .into_any_element()
    }

    fn render_areas_tree(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(tree) = self.areas_tree() else {
            return div().into_any_element();
        };
        let tree = match tree {
            Ok(tree) => tree.clone(),
            Err(message) => return status(message.clone(), cx).into_any_element(),
        };
        if tree.rows.is_empty() {
            let message = tree.notice.clone().unwrap_or_else(|| "No results".into());
            return status(message, cx).into_any_element();
        }
        let visible = visible_rows(&tree, &self.sidebar.areas_expanded);
        let current = self.selected_file().to_owned();
        let selected = self
            .pane
            .navigation
            .view_bindings()
            .map(|view| view.key.clone());
        let entity = cx.entity().downgrade();
        let epoch = self.view_query_generation;
        let notice = tree.notice.clone();
        let list = uniform_list("sidebar-areas", visible.len(), move |range, _, cx| {
            range
                .map(|slot| {
                    let position = visible[slot];
                    let row = &tree.rows[position.0];
                    let is_current = match &row.target {
                        Target::Branch { key, .. } => selected.as_ref() == Some(key),
                        Target::Note(path) | Target::File(path) => {
                            selected.is_none() && current == *path
                        }
                    };
                    area_row(
                        row,
                        position,
                        is_current,
                        tree.template.as_deref(),
                        &entity,
                        epoch,
                        cx,
                    )
                })
                .collect::<Vec<_>>()
        });
        v_flex()
            .size_full()
            .px_2()
            .pb_2()
            .overflow_hidden()
            .text_size(px(brand::READER_CHROME_FONT_SIZE))
            .children(notice.map(|message| status(message, cx)))
            .child(
                list.track_scroll(&self.areas_scroll)
                    .flex_1()
                    .min_h_0()
                    .w_full(),
            )
            .into_any_element()
    }
}

fn visible_rows(tree: &Tree, overrides: &BTreeSet<String>) -> Vec<(usize, bool)> {
    let mut visible = Vec::new();
    let mut index = 0;
    while let Some(row) = tree.rows.get(index) {
        if let Target::Branch {
            key,
            end,
            initially_expanded,
            ..
        } = &row.target
        {
            // Default-open rows store a collapsed override under their stable key.
            let expanded = *initially_expanded ^ overrides.contains(key);
            visible.push((index, expanded));
            index = if expanded { index + 1 } else { *end };
        } else {
            visible.push((index, false));
            index += 1;
        }
    }
    visible
}

fn status(message: String, cx: &App) -> Div {
    div()
        .px_2()
        .py_1()
        .text_color(brand::palette(cx).text_muted)
        .child(message)
}

fn area_row(
    row: &Row,
    (index, expanded): (usize, bool),
    selected: bool,
    template: Option<&str>,
    reader: &WeakEntity<Reader>,
    epoch: u64,
    cx: &App,
) -> AnyElement {
    let colors = brand::palette(cx);
    let tokens = brand::reader_palette(cx);
    let element = reader_sidebar_view::tree_row_base(format!("areas-row-{index}").into())
        .pl(px(4. + row.depth as f32 * 14.))
        .cursor_pointer()
        .when(selected, |row| {
            row.bg(colors.selected).font_weight(FontWeight::MEDIUM)
        })
        .when(!selected, |row| row.hover(move |row| row.bg(tokens.hover)));
    let label = div()
        .min_w_0()
        .overflow_hidden()
        .text_ellipsis()
        .child(row.label.clone());
    match &row.target {
        Target::Branch {
            key,
            count,
            bindings,
            home,
            end,
            ..
        } => {
            let toggle = reader.clone();
            let open = reader.clone();
            let toggle_key = key.clone();
            let key = key.clone();
            let view = template.map(str::to_owned).zip(bindings.clone());
            let home = home.clone();
            let has_children = *end > index + 1;
            element
                .when(row.depth == 0, |row| row.font_weight(FontWeight::SEMIBOLD))
                .when(has_children, |row| {
                    row.child(
                        div()
                            .id("areas-disclosure")
                            .flex_none()
                            .child(
                                Icon::new(if expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .xsmall()
                                .text_color(tokens.text_faint),
                            )
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                with_areas(&toggle, epoch, cx, |reader, cx| {
                                    toggle_branch(reader, &toggle_key, cx)
                                });
                            }),
                    )
                })
                .when(row.depth > 0, |row| {
                    row.child(
                        Icon::new(if expanded {
                            IconName::FolderOpen
                        } else {
                            IconName::Folder
                        })
                        .small()
                        .text_color(colors.text_muted),
                    )
                })
                .child(label)
                .when_some(*count, |row, count| {
                    row.child(div().text_color(colors.text_muted).child(count.to_string()))
                })
                .on_click(move |_, window, cx| {
                    with_areas(&open, epoch, cx, |reader, cx| {
                        if let Some((path, bindings)) = &view {
                            reader.open_note_landing(
                                path,
                                None,
                                None,
                                Some(prepared_links::Landing::View(bindings.clone())),
                                window,
                                cx,
                            );
                        } else if let Some(home) = &home {
                            if has_children && !expanded {
                                toggle_branch(reader, &key, cx);
                            }
                            reader.open_note(home, None, window, cx);
                        } else if has_children {
                            toggle_branch(reader, &key, cx);
                        }
                    })
                })
                .into_any_element()
        }
        Target::Note(path) | Target::File(path) => {
            let note = matches!(row.target, Target::Note(_));
            let open = reader.clone();
            let reveal = reader.clone();
            let open_path = path.clone();
            let reveal_path = path.clone();
            element
                .child(div().w(px(14.)).flex_none())
                .child(
                    Icon::new(if note {
                        IconName::FileText
                    } else {
                        IconName::File
                    })
                    .small()
                    .text_color(colors.text_muted),
                )
                .child(label)
                .on_click(move |_, window, cx| {
                    with_areas(&open, epoch, cx, |reader, cx| {
                        if note {
                            reader.open_note(&open_path, None, window, cx);
                        } else {
                            reader.preview_file(&open_path, window, cx);
                        }
                    })
                })
                .context_menu(move |menu, _, _| {
                    let reveal = reveal.clone();
                    let path = reveal_path.clone();
                    menu.item(PopupMenuItem::new("Reveal in Tree").on_click(
                        move |_, window, cx| {
                            with_areas(&reveal, epoch, cx, |reader, cx| {
                                reader.reveal_in_tree(&path, window, cx)
                            });
                        },
                    ))
                })
                .into_any_element()
        }
    }
}

fn with_areas(
    reader: &WeakEntity<Reader>,
    epoch: u64,
    cx: &mut App,
    action: impl FnOnce(&mut Reader, &mut Context<Reader>),
) {
    let _ = reader.update(cx, |reader, cx| {
        if reader.view_query_generation == epoch
            && reader.view_query_index.is_some()
            && reader.left_sidebar_mode() == LeftMode::Areas
        {
            action(reader, cx);
        }
    });
}

fn toggle_branch(reader: &mut Reader, key: &str, cx: &mut Context<Reader>) {
    if !reader.sidebar.areas_expanded.remove(key) {
        reader.sidebar.areas_expanded.insert(key.to_owned());
    }
    reader.save_sidebar(cx);
    cx.notify();
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    #[test]
    fn expansion_keys_of_missing_nodes_are_dropped() {
        let branch = |key: &str| Row {
            label: key.into(),
            depth: 0,
            target: Target::Branch {
                key: key.into(),
                count: None,
                end: 0,
                bindings: None,
                home: None,
                initially_expanded: false,
            },
        };
        let mut tree = Tree {
            rows: vec![branch("health"), branch("health::sleep")],
            inbox_count: 0,
            template: None,
            notice: None,
        };
        let mut expanded: BTreeSet<String> =
            ["health", "health::sleep", "gone"].map(String::from).into();
        assert!(retain_known_keys(&mut expanded, &tree));
        assert_eq!(
            expanded,
            ["health", "health::sleep"].map(String::from).into()
        );
        assert!(!retain_known_keys(&mut expanded, &tree));

        // A truncated tree may be partial: it drops nothing.
        tree.rows.truncate(1);
        tree.notice = Some("Areas results were truncated".into());
        assert!(!retain_known_keys(&mut expanded, &tree));
        assert_eq!(expanded.len(), 2);
    }
}
