//! View ownership and source evidence for Reader task changes.
use okilum_core::{
    task_edit::Change,
    tasks::{Index, Task},
};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

/// The app supplies the identity of the displayed content.
pub struct TaskView<'a, Content> {
    pub root: &'a Path,
    pub state: &'a Path,
    pub index_directory: Option<&'a Path>,
    pub navigation: u64,
    pub document: &'a str,
    pub content: &'a Content,
}

/// A task change and its Undo belong to the view that offered the action.
#[derive(Clone)]
pub struct Owner<Content> {
    root: PathBuf,
    state: PathBuf,
    index_directory: Option<PathBuf>,
    navigation: u64,
    document: String,
    content: Content,
}

impl<Content: Clone + PartialEq> Owner<Content> {
    pub fn capture(view: TaskView<'_, Content>) -> Self {
        Self {
            root: view.root.to_owned(),
            state: view.state.to_owned(),
            index_directory: view.index_directory.map(Path::to_owned),
            navigation: view.navigation,
            document: view.document.to_owned(),
            content: view.content.clone(),
        }
    }

    pub fn matches(&self, view: TaskView<'_, Content>) -> bool {
        self.root == view.root
            && self.state == view.state
            && self.index_directory.as_deref() == view.index_directory
            && self.navigation == view.navigation
            && self.document == view.document
            && &self.content == view.content
    }
}

impl<Content> Owner<Content> {
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn drafts_directory(&self) -> PathBuf {
        self.state.join("editor-drafts")
    }
}

/// Retains the displayed source evidence even when a direct action is retried
/// after an exact Undo. The current publication still owns the action.
#[derive(Clone)]
pub struct DisplayedTask {
    index: Arc<Index>,
    publication: Arc<Index>,
    task: Task,
}

impl DisplayedTask {
    pub fn new(index: Arc<Index>, publication: Arc<Index>, task: Task) -> Self {
        Self {
            index,
            publication,
            task,
        }
    }

    pub fn is_from_publication(&self) -> bool {
        Arc::ptr_eq(&self.index, &self.publication)
    }

    pub fn is_current(&self, publication: Option<&Arc<Index>>) -> bool {
        publication.is_some_and(|index| Arc::ptr_eq(index, &self.publication))
            && self.index.note_tasks(&self.task.path).contains(&self.task)
    }

    pub fn scheduled_date(&self, today: impl FnOnce() -> time::Date) -> time::Date {
        self.task.scheduled.unwrap_or_else(today)
    }

    pub fn source(&self) -> (&Index, &Task) {
        (&self.index, &self.task)
    }
}

pub fn view_check(
    index: &Index,
    task: &Task,
    expected_rev: &str,
    checked: bool,
    done: time::Date,
) -> Option<Change> {
    (index.note_revision(&task.path) == Some(expected_rev))
        .then_some(Change::CheckWithDone { checked, done })
}

/// A view change can revoke queued work and suppress its result in the UI.
#[derive(Clone, Default)]
pub struct TaskLease {
    revoked: Arc<AtomicBool>,
}

impl TaskLease {
    pub fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
    }

    pub fn is_valid(&self) -> bool {
        !self.revoked.load(Ordering::Acquire)
    }
}
