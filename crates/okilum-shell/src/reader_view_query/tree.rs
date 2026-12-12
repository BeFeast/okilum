//! The Reader presents the core tree with pane-local disclosure state.
use super::{actions::OpenTarget, *};
use std::{cell::RefCell, collections::BTreeSet, rc::Rc};

pub(super) type Expansion = Rc<RefCell<BTreeSet<SharedString>>>;

pub(super) struct Tree {
    id: SharedString,
    rows: Vec<TreeRow>,
}

struct TreeRow {
    label: String,
    target: Target,
}

enum Target {
    Branch {
        key: SharedString,
        count: usize,
        children: Vec<TreeRow>,
    },
    Leaf(Arc<OpenTarget>),
}

impl Tree {
    pub(super) fn new(
        section: &view::Section,
        nodes: &[view::TreeNode],
        tasks: Option<&Arc<TasksIndex>>,
    ) -> Self {
        Self {
            id: format!("reader-tree-{}", section.id).into(),
            rows: branches(section, nodes, tasks, &mut Vec::new()),
        }
    }

    pub(super) fn render(
        &self,
        expansion: &Expansion,
        nonce: &str,
        reader: &WeakEntity<Reader>,
        root: &Path,
        cx: &App,
    ) -> Stateful<Div> {
        let render = RenderTree {
            expansion,
            nonce,
            reader,
            root,
            cx,
        };
        render
            .append(v_flex().w_full().min_w_0().py_1(), &self.rows, 0)
            .id(self.id.clone())
    }
}

fn branches<'a>(
    section: &view::Section,
    nodes: &'a [view::TreeNode],
    tasks: Option<&Arc<TasksIndex>>,
    path: &mut Vec<(&'a str, &'a serde_json::Value)>,
) -> Vec<TreeRow> {
    nodes
        .iter()
        .map(|node| {
            path.push((&node.field, &node.value));
            let key = serde_json::to_string(&(&section.id, &path))
                .expect("serializable Reader tree branch")
                .into();
            let mut children = branches(section, &node.children, tasks, path);
            path.pop();
            children.extend(node.rows.iter().filter_map(|&index| {
                let row = section.rows.get(index)?;
                let label = ["title", "text", "heading"]
                    .iter()
                    .find_map(|field| row.fields.get(*field)?.as_str().filter(|s| !s.is_empty()))
                    .map_or_else(|| Vault::title_of(&row.path), str::to_owned);
                Some(TreeRow {
                    label,
                    target: Target::Leaf(Arc::new(OpenTarget::from_row(row, tasks))),
                })
            }));
            TreeRow {
                label: node.label.clone(),
                target: Target::Branch {
                    key,
                    count: node.count,
                    children,
                },
            }
        })
        .collect()
}

struct RenderTree<'a> {
    expansion: &'a Expansion,
    nonce: &'a str,
    reader: &'a WeakEntity<Reader>,
    root: &'a Path,
    cx: &'a App,
}

impl RenderTree<'_> {
    fn append(&self, mut tree: Div, rows: &[TreeRow], depth: usize) -> Div {
        for (index, row) in rows.iter().enumerate() {
            let tokens = brand::reader_palette(self.cx);
            let reader = self.reader.clone();
            let nonce = self.nonce.to_owned();
            let element = reader_sidebar_view::tree_row_base(SharedString::from(format!(
                "reader-tree-row-{index}"
            )))
            .pl(px(4. + depth as f32 * 14.))
            .text_sm()
            .cursor_pointer()
            .hover(move |row| row.bg(tokens.hover));
            let label = div().min_w_0().truncate().child(row.label.clone());
            match &row.target {
                Target::Branch {
                    key,
                    count,
                    children,
                } => {
                    let expanded = self.expansion.borrow().contains(key);
                    let expansion = self.expansion.clone();
                    let toggle = key.clone();
                    tree = tree.child(
                        element
                            .when(depth == 0, |row| row.font_weight(FontWeight::SEMIBOLD))
                            .child(
                                Icon::new(if expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .xsmall()
                                .text_color(tokens.text_faint),
                            )
                            .child(label)
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(self.cx.theme().muted_foreground)
                                    .child(count.to_string()),
                            )
                            .on_click(move |_, _, cx| {
                                let _ = reader.update(cx, |reader, cx| {
                                    if is_current(reader, &nonce) {
                                        let mut expanded = expansion.borrow_mut();
                                        if !expanded.remove(&toggle) {
                                            expanded.insert(toggle.clone());
                                        }
                                        cx.notify();
                                    }
                                });
                            }),
                    );
                    if expanded {
                        tree = tree.child(
                            self.append(v_flex().w_full().min_w_0(), children, depth + 1)
                                .id(key.clone()),
                        );
                    }
                }
                Target::Leaf(target) => {
                    let preview =
                        reader_title_nav::Entry::file(&target.path, Vault::title_of(&target.path));
                    let target = target.clone();
                    let element = element
                        .child(
                            Icon::new(IconName::FileText)
                                .small()
                                .text_color(self.cx.theme().muted_foreground),
                        )
                        .child(label)
                        .on_click(move |_, window, cx| {
                            let _ = reader.update(cx, |reader, cx| {
                                if is_current(reader, &nonce) {
                                    target.open(reader, window, cx);
                                }
                            });
                        });
                    tree = tree.child(
                        reader_recent::list_hover(element, self.root, preview).segment(index),
                    );
                }
            }
        }
        tree
    }
}

fn is_current(reader: &Reader, nonce: &str) -> bool {
    reader
        .pane
        .query_navigation
        .active
        .borrow()
        .as_ref()
        .is_some_and(|content| content.actions.matches_nonce(nonce))
}
