//! Adapter connecting declarative view Markdown rendering to Reader action blocks (#3241).
use super::actions;
use okilum_core::{
    records::Projection,
    tasks::Index as TasksIndex,
    view::{Row, Section, TreeNode, ViewResult},
    Vault,
};
use okilum_shell_text::{
    reader_view_query_graph::Graph,
    reader_view_query_markdown::{self, BlockSink},
};
use std::sync::Arc;

impl BlockSink for actions::Blocks {
    fn open_url(&mut self, row: &Row, tasks: Option<&Arc<TasksIndex>>) -> String {
        actions::Blocks::open_url(self, row, tasks)
    }

    fn push(
        &mut self,
        section: &Section,
        rows: &[Row],
        projection: &Projection,
        tasks: Option<&Arc<TasksIndex>>,
    ) -> usize {
        actions::Blocks::push(self, section, rows, projection, tasks)
    }

    fn push_graph(&mut self, graph: Graph) -> usize {
        actions::Blocks::push_graph(self, graph)
    }

    fn push_tree(
        &mut self,
        section: &Section,
        nodes: &[TreeNode],
        tasks: Option<&Arc<TasksIndex>>,
    ) -> usize {
        actions::Blocks::push_tree(self, section, nodes, tasks)
    }

    fn push_display(
        &mut self,
        section: &Section,
        projection: &Projection,
        tasks: Option<&Arc<TasksIndex>>,
    ) -> usize {
        actions::Blocks::push_display(self, section, projection, tasks)
    }

    fn fence(&self, index: usize) -> String {
        actions::Blocks::fence(self, index)
    }
}

pub(super) fn render(
    result: &ViewResult,
    projection: &Projection,
    vault: &Vault,
    tasks: Option<&Arc<TasksIndex>>,
) -> (String, actions::Blocks) {
    let mut blocks = actions::Blocks::new();
    let markdown =
        reader_view_query_markdown::render_into(result, projection, vault, tasks, &mut blocks);
    (markdown, blocks)
}

pub(super) use reader_view_query_markdown::unavailable;
