//! Native declarative-view action blocks, tree, board, cards, and timeline UI
//! below the okilum app crate (epic #3241). Nothing here knows `Reader`;
//! app-level open/check/set/thread/hover operations come through [`ViewQueryHost`].
use crate::reader_view_query_actions::{
    find_indexed_task, plain_value, row_checked, row_source, row_thread, TimelineDate,
};
use crate::reader_view_query_graph::Graph;
use crate::reader_view_query_markdown::{self, BlockSink};
use crate::reader_view_query_set::{build_actions, SetAction};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::{
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    text::{markdown_ast, MarkdownNode},
    v_flex, ActiveTheme as _, Icon, IconName, Sizable as _,
};
use okilum_core::{
    records::{FieldSchema, Projection},
    tasks::{Index as TasksIndex, Task as IndexedTask},
    view::{Row, Section, Show, TreeNode, ViewResult},
    Vault,
};
use okilum_shell_kit::wrapped_label::wrapped_label;
use okilum_shell_kit::{brand, reader_sidebar::tree_chrome::tree_row_base};
use std::{
    cell::RefCell, cmp::Reverse, collections::BTreeSet, ops::Range, path::Path, rc::Rc, sync::Arc,
};

const ROW_LABEL_LINE: Rems = Rems(1.25);
const ACTION_FENCE_PREFIX: &str = "okilum-view-actions-";
/// Link scheme for rows drawn as plain Markdown (list, table, sections, log).
const OPEN_URL_PREFIX: &str = "okilum-view-open:";

pub type Expansion = Rc<RefCell<BTreeSet<SharedString>>>;

pub struct Blocks {
    nonce: String,
    lang: String,
    items: Vec<ActionBlock>,
    opens: Vec<OpenTarget>,
}

/// Where a view row opens: its task, heading anchor, line, or the note.
#[derive(Clone)]
pub struct OpenTarget {
    pub path: String,
    pub line: Option<usize>,
    pub anchor: Option<String>,
    pub task: Option<IndexedTask>,
}

impl OpenTarget {
    pub fn from_row(row: &Row, tasks: Option<&Arc<TasksIndex>>) -> Self {
        Self {
            path: row.path.clone(),
            line: row.line,
            anchor: row.anchor.clone(),
            task: find_indexed_task(tasks, &row.path, row.line, None),
        }
    }
}

pub struct ActionBlock {
    show: Show,
    cols: Vec<String>,
    rows: Vec<ActionRow>,
    groups: Vec<DisplayGroup>,
    graph: Option<Graph>,
    tree: Option<Tree>,
}

pub struct DisplayGroup {
    label: String,
    summary: String,
    pub rows: Range<usize>,
}

impl DisplayGroup {
    pub fn heading(&self, cx: &App) -> Div {
        v_flex()
            .gap_1()
            .when(!self.label.is_empty(), |heading| {
                heading.child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(self.label.clone()),
                )
            })
            .when(!self.summary.is_empty(), |heading| {
                heading.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(self.summary.clone()),
                )
            })
    }
}

pub struct ActionRow {
    path: String,
    line: Option<usize>,
    anchor: Option<String>,
    rev: String,
    primary: String,
    meta: Vec<String>,
    check: Option<CheckAction>,
    sets: Vec<SetAction>,
    thread: Option<String>,
    open_task: Option<IndexedTask>,
    pub date: Option<TimelineDate>,
}

#[derive(Clone)]
struct CheckAction {
    checked: bool,
    schema: Arc<FieldSchema>,
    index: Option<Arc<TasksIndex>>,
    task: Option<IndexedTask>,
}

#[derive(Clone)]
pub struct BlockRef {
    pub nonce: String,
    pub index: usize,
    pub raw: String,
}

pub type OpenTargetFn = Rc<dyn Fn(&OpenTarget, &mut Window, &mut App)>;
pub type CheckTaskFn = Rc<
    dyn Fn(
        Option<Arc<TasksIndex>>,
        Option<IndexedTask>,
        &str,
        bool,
        &FieldSchema,
        &mut Window,
        &mut App,
    ),
>;
pub type RenderSetControlFn = Rc<dyn Fn(&SetAction, &str, &str, &str, usize, usize) -> AnyElement>;
pub type OpenThreadFn = Rc<dyn Fn(&str, &mut Window, &mut App)>;
pub type RenderGraphFn = Rc<dyn Fn(&Graph, &App) -> AnyElement>;
pub type ListHoverFn = Rc<dyn Fn(Stateful<Div>, &Path, &str, usize) -> AnyElement>;
pub type ToggleBranchFn = Rc<dyn Fn(&str, &Expansion, &SharedString, &mut App)>;
pub type OpenTreeTargetFn = Rc<dyn Fn(&str, &OpenTarget, &mut Window, &mut App)>;

#[derive(Clone)]
pub struct ViewQueryHost {
    pub open_target: OpenTargetFn,
    pub check_task: CheckTaskFn,
    pub render_set_control: RenderSetControlFn,
    pub open_thread: OpenThreadFn,
    pub render_graph: RenderGraphFn,
    pub list_hover: ListHoverFn,
    pub toggle_branch: ToggleBranchFn,
    pub open_tree_target: OpenTreeTargetFn,
}

impl Default for Blocks {
    fn default() -> Self {
        Self::new()
    }
}

impl Blocks {
    pub fn new() -> Self {
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let lang = format!("{ACTION_FENCE_PREFIX}{nonce}");
        Self {
            nonce,
            lang,
            items: Vec::new(),
            opens: Vec::new(),
        }
    }

    /// Register a plain Markdown row and return the link URL that opens it.
    pub fn open_url(&mut self, row: &Row, tasks: Option<&Arc<TasksIndex>>) -> String {
        let index = self.opens.len();
        self.opens.push(OpenTarget::from_row(row, tasks));
        format!("{OPEN_URL_PREFIX}{}/{index}", self.nonce)
    }

    /// The row behind a link from `open_url`, if it belongs to these blocks.
    pub fn open_target(&self, url: &str) -> Option<&OpenTarget> {
        let (nonce, index) = url.strip_prefix(OPEN_URL_PREFIX)?.split_once('/')?;
        (nonce == self.nonce)
            .then(|| self.opens.get(index.parse::<usize>().ok()?))
            .flatten()
    }

    pub fn is_open_url(url: &str) -> bool {
        url.starts_with(OPEN_URL_PREFIX)
    }

    pub fn push(
        &mut self,
        section: &Section,
        rows: &[Row],
        projection: &Projection,
        tasks: Option<&Arc<TasksIndex>>,
    ) -> usize {
        let index = self.items.len();
        let rows = rows
            .iter()
            .map(|row| build_row(section, row, projection, tasks))
            .collect();
        self.items.push(ActionBlock {
            show: section.show,
            cols: section.cols.clone(),
            rows,
            groups: Vec::new(),
            graph: None,
            tree: None,
        });
        index
    }

    pub fn push_graph(&mut self, graph: Graph) -> usize {
        let index = self.items.len();
        self.items.push(ActionBlock {
            show: Show::Graph,
            cols: Vec::new(),
            rows: Vec::new(),
            groups: Vec::new(),
            graph: Some(graph),
            tree: None,
        });
        index
    }

    pub fn push_tree(
        &mut self,
        section: &Section,
        nodes: &[TreeNode],
        tasks: Option<&Arc<TasksIndex>>,
    ) -> usize {
        let index = self.items.len();
        self.items.push(ActionBlock {
            show: Show::Tree,
            cols: Vec::new(),
            rows: Vec::new(),
            groups: Vec::new(),
            graph: None,
            tree: Some(Tree::new(section, nodes, tasks)),
        });
        index
    }

    pub fn matches_nonce(&self, nonce: &str) -> bool {
        self.nonce == nonce
    }

    pub fn get(&self, index: usize) -> Option<&ActionBlock> {
        self.items.get(index)
    }

    pub fn push_display(
        &mut self,
        section: &Section,
        projection: &Projection,
        tasks: Option<&Arc<TasksIndex>>,
    ) -> usize {
        let index = self.push(section, &section.rows, projection, tasks);
        let mut offset = 0;
        let mut groups: Vec<_> = section
            .groups
            .iter()
            .map(|group| {
                let end = offset + group.count.min(section.rows.len() - offset);
                let rows = offset..end;
                offset = end;
                DisplayGroup {
                    label: group
                        .key
                        .iter()
                        .map(|key| {
                            if key.is_null() {
                                "(none)".into()
                            } else {
                                plain_value(key)
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(" / "),
                    summary: group
                        .agg
                        .iter()
                        .map(|(name, value)| format!("{name} {}", plain_value(value)))
                        .collect::<Vec<_>>()
                        .join(" · "),
                    rows,
                }
            })
            .collect();
        if groups.is_empty() {
            groups.push(DisplayGroup {
                label: String::new(),
                summary: String::new(),
                rows: 0..section.rows.len(),
            });
        }
        let block = &mut self.items[index];
        if block.show == Show::Timeline {
            for group in &groups {
                sort_timeline(&mut block.rows[group.rows.clone()]);
            }
        }
        block.groups = groups;
        index
    }

    pub fn fence(&self, index: usize) -> String {
        format!("```{}\n{index}\n```\n", self.lang)
    }
}

impl BlockSink for Blocks {
    fn open_url(&mut self, row: &Row, tasks: Option<&Arc<TasksIndex>>) -> String {
        Blocks::open_url(self, row, tasks)
    }

    fn push(
        &mut self,
        section: &Section,
        rows: &[Row],
        projection: &Projection,
        tasks: Option<&Arc<TasksIndex>>,
    ) -> usize {
        Blocks::push(self, section, rows, projection, tasks)
    }

    fn push_graph(&mut self, graph: Graph) -> usize {
        Blocks::push_graph(self, graph)
    }

    fn push_tree(
        &mut self,
        section: &Section,
        nodes: &[TreeNode],
        tasks: Option<&Arc<TasksIndex>>,
    ) -> usize {
        Blocks::push_tree(self, section, nodes, tasks)
    }

    fn push_display(
        &mut self,
        section: &Section,
        projection: &Projection,
        tasks: Option<&Arc<TasksIndex>>,
    ) -> usize {
        Blocks::push_display(self, section, projection, tasks)
    }

    fn fence(&self, index: usize) -> String {
        Blocks::fence(self, index)
    }
}

pub fn render_document(
    result: &ViewResult,
    projection: &Projection,
    vault: &Vault,
    tasks: Option<&Arc<TasksIndex>>,
) -> (String, Blocks) {
    let mut blocks = Blocks::new();
    let markdown =
        reader_view_query_markdown::render_into(result, projection, vault, tasks, &mut blocks);
    (markdown, blocks)
}

fn build_row(
    section: &Section,
    row: &Row,
    projection: &Projection,
    tasks: Option<&Arc<TasksIndex>>,
) -> ActionRow {
    let at = section
        .at
        .as_deref()
        .filter(|_| section.show == Show::Timeline);
    let sets = build_actions(row, projection);
    let mut values: Vec<String> = section
        .cols
        .iter()
        .enumerate()
        .filter(|(_, key)| Some(key.as_str()) != at)
        .filter(|(ix, key)| *ix == 0 || !sets.iter().any(|s| s.field.name() == key.as_str()))
        .filter_map(|(_, key)| row.fields.get(key))
        .map(plain_value)
        .filter(|cell| !cell.is_empty())
        .collect();
    let primary = if values.is_empty() {
        row_source(&row.path, row.line)
    } else {
        values.remove(0)
    };
    let open_task = find_indexed_task(tasks, &row.path, row.line, None);
    let check = row.actions.iter().any(|action| action == "check").then(|| {
        let task = find_indexed_task(tasks, &row.path, row.line, Some(&row.rev));
        let checked = row_checked(projection, row, task.as_ref());
        CheckAction {
            checked,
            schema: projection.schema_arc(),
            index: tasks.cloned(),
            task,
        }
    });
    let thread = row_thread(projection, row);
    ActionRow {
        path: row.path.clone(),
        line: row.line,
        anchor: row.anchor.clone(),
        rev: row.rev.clone(),
        primary,
        meta: values,
        check,
        sets,
        thread,
        open_task,
        date: at.and_then(|key| TimelineDate::from_value(row.fields.get(key)?)),
    }
}

pub fn parse_block(
    node: &markdown_ast::Node,
    cx: &gpui_component::text::MarkdownParseContext<'_>,
) -> Option<MarkdownNode> {
    let markdown_ast::Node::Code(code) = node else {
        return None;
    };
    let nonce = code.lang.as_deref()?.strip_prefix(ACTION_FENCE_PREFIX)?;
    if nonce.is_empty() {
        return None;
    }
    let index = code.value.trim().parse::<usize>().ok()?;
    let raw = cx.node_source(node).unwrap_or("").to_owned();
    Some(
        MarkdownNode::new(
            "view-action-rows",
            BlockRef {
                nonce: nonce.to_owned(),
                index,
                raw: raw.clone(),
            },
        )
        .text(raw.clone())
        .markdown(raw),
    )
}

pub fn render_block(
    block: &ActionBlock,
    expansion: &Expansion,
    nonce: &str,
    block_ix: usize,
    root: &Path,
    host: &ViewQueryHost,
    cx: &App,
) -> AnyElement {
    if let Some(tree) = &block.tree {
        return tree
            .render(expansion, nonce, root, host, cx)
            .into_any_element();
    }
    let render = RowRenderer {
        nonce,
        block_ix,
        root,
        host,
        cx,
    };
    let muted = cx.theme().muted_foreground;
    let mut column = v_flex()
        .id(SharedString::from(format!(
            "view-action-block-{nonce}-{block_ix}"
        )))
        .debug_selector(move || format!("view-action-block-{block_ix}"))
        .w_full()
        .min_w_0()
        .gap_1()
        .py_1();
    let display = match block.show {
        Show::Board => Some(render_board(&block.groups, &block.rows, &render).into_any_element()),
        Show::Cards => Some(render_cards(&block.groups, &block.rows, &render).into_any_element()),
        Show::Timeline => {
            Some(render_timeline(&block.groups, &block.rows, &render).into_any_element())
        }
        Show::Graph => block
            .graph
            .as_ref()
            .map(|graph| (host.render_graph)(graph, cx)),
        _ => None,
    };
    if let Some(display) = display {
        return column.child(display).into_any_element();
    }
    if block.show != Show::List && !block.cols.is_empty() {
        column = column.child(
            h_flex()
                .w_full()
                .gap_2()
                .pb_1()
                .border_b_1()
                .border_color(cx.theme().border)
                .text_xs()
                .text_color(muted)
                .children(block.cols.iter().enumerate().map(|(ix, col)| {
                    if ix == 0 {
                        div().flex_1().min_w_0().child(col.clone())
                    } else {
                        div().flex_shrink_0().px_2().child(col.clone())
                    }
                })),
        );
    }
    column
        .children(
            block
                .rows
                .iter()
                .enumerate()
                .map(|(row_ix, row)| render.row(row_ix, row, false)),
        )
        .into_any_element()
}

struct RowRenderer<'a> {
    nonce: &'a str,
    block_ix: usize,
    root: &'a Path,
    host: &'a ViewQueryHost,
    cx: &'a App,
}

impl RowRenderer<'_> {
    fn row(&self, row_ix: usize, row: &ActionRow, stacked: bool) -> AnyElement {
        let Self {
            nonce,
            block_ix,
            root,
            host,
            cx,
        } = *self;
        let muted = cx.theme().muted_foreground;
        let open_target_fn = host.open_target.clone();
        let open_target = OpenTarget {
            path: row.path.clone(),
            line: row.line,
            anchor: row.anchor.clone(),
            task: row.open_task.clone(),
        };
        let mut line = h_flex()
            .id(SharedString::from(format!(
                "view-action-row-{nonce}-{block_ix}-{row_ix}"
            )))
            .debug_selector(move || format!("view-action-row-{block_ix}-{row_ix}"))
            .w_full()
            .min_w_0()
            .min_h(px(30.))
            .gap_2()
            .items_center();

        if let Some(check) = &row.check {
            let check_fn = host.check_task.clone();
            let check_index = check.index.clone();
            let check_task = check.task.clone();
            let check_rev = row.rev.clone();
            let schema = check.schema.clone();
            let checked = check.checked;
            line = line.child(
                div()
                    .flex_shrink_0()
                    .debug_selector(move || format!("view-action-check-{block_ix}-{row_ix}"))
                    .child(
                        Checkbox::new(SharedString::from(format!(
                            "view-check-{nonce}-{block_ix}-{row_ix}"
                        )))
                        .checked(checked)
                        .accessibility_label(row.primary.clone())
                        .tooltip(if checked {
                            "Reopen task"
                        } else {
                            "Complete task"
                        })
                        .on_click(move |next, window, cx| {
                            check_fn(
                                check_index.clone(),
                                check_task.clone(),
                                &check_rev,
                                *next,
                                &schema,
                                window,
                                cx,
                            );
                        }),
                    ),
            );
        }

        line = line
            .child(
                Button::new(SharedString::from(format!(
                    "view-open-{nonce}-{block_ix}-{row_ix}"
                )))
                .small()
                .ghost()
                .justify_start()
                .px_0()
                .flex_1()
                .min_w_0()
                .text_sm()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .accessibility_label(row.primary.clone())
                .debug_selector(move || format!("view-action-open-{block_ix}-{row_ix}"))
                .on_click(move |_, window, cx| {
                    open_target_fn(&open_target, window, cx);
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .line_height(ROW_LABEL_LINE)
                        .when(stacked, |title| title.font_weight(FontWeight::SEMIBOLD))
                        .truncate()
                        .child(row.primary.clone()),
                ),
            )
            .when(!stacked, |line| {
                line.children(row.meta.iter().map(|cell| {
                    div()
                        .flex_shrink_0()
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .text_xs()
                        .text_color(muted)
                        .bg(muted.opacity(0.08))
                        .child(cell.clone())
                }))
            });

        for set_action in &row.sets {
            line = line.child((host.render_set_control)(
                set_action, &row.path, &row.rev, nonce, block_ix, row_ix,
            ));
        }

        if let Some(thread_url) = &row.thread {
            let open_thread_fn = host.open_thread.clone();
            let thread_url = thread_url.clone();
            line = line.child(
                Button::new(SharedString::from(format!(
                    "view-thread-{nonce}-{block_ix}-{row_ix}"
                )))
                .small()
                .ghost()
                .flex_shrink_0()
                .label("Open in T3")
                .tooltip(format!("Open in T3 ({thread_url})"))
                .debug_selector(move || format!("view-action-thread-{block_ix}-{row_ix}"))
                .on_click(move |_, window, cx| {
                    open_thread_fn(&thread_url, window, cx);
                }),
            );
        }

        let line = (host.list_hover)(line, root, &row.path, row_ix);
        if stacked && !row.meta.is_empty() {
            v_flex()
                .w_full()
                .min_w_0()
                .child(line)
                .children(row.meta.iter().enumerate().map(|(index, cell)| {
                    div()
                        .text_xs()
                        .text_color(muted)
                        .whitespace_normal()
                        .child(wrapped_label(
                            SharedString::from(format!(
                                "view-meta-{nonce}-{block_ix}-{row_ix}-{index}"
                            )),
                            cell.clone(),
                        ))
                }))
                .into_any_element()
        } else {
            line
        }
    }
}

fn card(content: AnyElement, cx: &App) -> Div {
    let colors = brand::palette(cx);
    v_flex()
        .min_w_0()
        .p_3()
        .border_1()
        .border_color(colors.border_subtle)
        .rounded_md()
        .bg(colors.surface_raised)
        .child(content)
}

fn render_cards(groups: &[DisplayGroup], rows: &[ActionRow], render: &RowRenderer) -> Div {
    v_flex()
        .w_full()
        .gap_3()
        .children(groups.iter().map(|group| {
            group.heading(render.cx).child(
                h_flex()
                    .w_full()
                    .items_stretch()
                    .flex_wrap()
                    .gap_2()
                    .children(group.rows.clone().map(|index| {
                        card(render.row(index, &rows[index], true), render.cx)
                            .flex_1()
                            .flex_basis(px(180.))
                    })),
            )
        }))
}

fn render_board(
    groups: &[DisplayGroup],
    rows: &[ActionRow],
    render: &RowRenderer,
) -> impl IntoElement {
    div()
        .id("view-board-scroll")
        .w_full()
        .min_w_0()
        .overflow_x_scroll()
        .restrict_scroll_to_axis()
        .child(
            h_flex()
                .items_start()
                .gap_2()
                .children(groups.iter().map(|group| {
                    v_flex()
                        .w(px(192.))
                        .flex_shrink_0()
                        .gap_2()
                        .child(group.heading(render.cx))
                        .children(group.rows.clone().map(|index| {
                            card(render.row(index, &rows[index], true), render.cx).w_full()
                        }))
                })),
        )
}

fn sort_timeline(rows: &mut [ActionRow]) {
    // Keep the query order for ties and show undated rows at the end of their lane.
    rows.sort_by_key(|row| {
        let date = row.date.as_ref();
        (date.is_none(), date.map(|date| Reverse(date.instant)))
    });
}

fn render_timeline(groups: &[DisplayGroup], rows: &[ActionRow], render: &RowRenderer) -> Div {
    let theme = render.cx.theme();
    v_flex()
        .w_full()
        .gap_3()
        .children(groups.iter().map(|group| {
            group
                .heading(render.cx)
                .child(v_flex().w_full().children(group.rows.clone().map(|index| {
                    let row = &rows[index];
                    let label = row.date.as_ref().map_or("No date", |date| &date.label);
                    h_flex()
                        .w_full()
                        .items_start()
                        .gap_2()
                        .child(
                            div()
                                .w(px(112.))
                                .flex_shrink_0()
                                .py_1()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(label.to_owned()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .border_l_1()
                                .border_color(theme.border)
                                .pl_2()
                                .child(render.row(index, row, true)),
                        )
                })))
        }))
}

struct Tree {
    id: SharedString,
    rows: Vec<TreeRow>,
}

struct TreeRow {
    label: String,
    target: TreeTarget,
}

enum TreeTarget {
    Branch {
        key: SharedString,
        count: usize,
        children: Vec<TreeRow>,
    },
    Leaf(Arc<OpenTarget>),
}

impl Tree {
    fn new(section: &Section, nodes: &[TreeNode], tasks: Option<&Arc<TasksIndex>>) -> Self {
        Self {
            id: format!("reader-tree-{}", section.id).into(),
            rows: branches(section, nodes, tasks, &mut Vec::new()),
        }
    }

    fn render(
        &self,
        expansion: &Expansion,
        nonce: &str,
        root: &Path,
        host: &ViewQueryHost,
        cx: &App,
    ) -> Stateful<Div> {
        let render = RenderTree {
            expansion,
            nonce,
            root,
            host,
            cx,
        };
        render
            .append(v_flex().w_full().min_w_0().py_1(), &self.rows, 0)
            .id(self.id.clone())
    }
}

fn branches<'a>(
    section: &Section,
    nodes: &'a [TreeNode],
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
                    target: TreeTarget::Leaf(Arc::new(OpenTarget::from_row(row, tasks))),
                })
            }));
            TreeRow {
                label: node.label.clone(),
                target: TreeTarget::Branch {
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
    root: &'a Path,
    host: &'a ViewQueryHost,
    cx: &'a App,
}

impl RenderTree<'_> {
    fn append(&self, mut tree: Div, rows: &[TreeRow], depth: usize) -> Div {
        for (index, row) in rows.iter().enumerate() {
            let tokens = brand::reader_palette(self.cx);
            let nonce = self.nonce.to_owned();
            let element = tree_row_base(SharedString::from(format!("reader-tree-row-{index}")))
                .pl(px(4. + depth as f32 * 14.))
                .text_sm()
                .cursor_pointer()
                .hover(move |row| row.bg(tokens.hover));
            let label = div().min_w_0().truncate().child(row.label.clone());
            match &row.target {
                TreeTarget::Branch {
                    key,
                    count,
                    children,
                } => {
                    let expanded = self.expansion.borrow().contains(key);
                    let expansion = self.expansion.clone();
                    let toggle = key.clone();
                    let toggle_fn = self.host.toggle_branch.clone();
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
                                toggle_fn(&nonce, &expansion, &toggle, cx);
                            }),
                    );
                    if expanded {
                        tree = tree.child(
                            self.append(v_flex().w_full().min_w_0(), children, depth + 1)
                                .id(key.clone()),
                        );
                    }
                }
                TreeTarget::Leaf(target) => {
                    let open_tree_fn = self.host.open_tree_target.clone();
                    let path = target.path.clone();
                    let target = target.clone();
                    let element = element
                        .child(
                            Icon::new(IconName::FileText)
                                .small()
                                .text_color(self.cx.theme().muted_foreground),
                        )
                        .child(label)
                        .on_click(move |_, window, cx| {
                            open_tree_fn(&nonce, &target, window, cx);
                        });
                    tree = tree.child((self.host.list_hover)(element, self.root, &path, index));
                }
            }
        }
        tree
    }
}
