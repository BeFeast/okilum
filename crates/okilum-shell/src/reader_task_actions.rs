//! UI workers retain displayed evidence and delegate every write to FileEditor.
use super::*;
use gpui_component::notification::Notification;
use okilum_core::{
    task_edit::{self, write::Receipt, Change},
    tasks::{Index, Task},
};
use okilum_shell_kit::reader_task_actions::{
    view_check, DisplayedTask, Owner, TaskLease, TaskView,
};

type TaskOwner = Owner<Entity<TextViewState>>;

fn task_view(reader: &Reader) -> Option<TaskView<'_, Entity<TextViewState>>> {
    if reader.pane.editing.is_some() {
        return None;
    }
    Some(TaskView {
        root: &reader.vault_root,
        state: reader.session_directory.as_deref()?,
        index_directory: reader.index_dir.as_deref(),
        navigation: reader.pane.navigation.generation,
        document: &reader.pane.current_rel,
        content: &reader.pane.content,
    })
}

/// A calendar belongs to the exact Reader, dashboard and displayed index which
/// opened it. Navigation/rebind cannot retarget it to a matching row elsewhere.
#[derive(Clone)]
pub(super) struct TaskAction {
    owner: TaskOwner,
    displayed: DisplayedTask,
}
impl TaskAction {
    pub(super) fn capture(reader: &Reader, index: Arc<Index>, task: Task) -> Option<Self> {
        let action = Self::from_displayed(reader, index, task)?;
        // A newly opened calendar must use the CURRENT displayed publication.
        action.displayed.is_from_publication().then_some(action)
    }
    fn from_displayed(reader: &Reader, index: Arc<Index>, task: Task) -> Option<Self> {
        let owner = Owner::capture(task_view(reader)?);
        let publication = reader.tasks_index.clone()?;
        let action = Self {
            owner,
            displayed: DisplayedTask::new(index, publication, task),
        };
        action.current(reader).then_some(action)
    }
    pub(super) fn scheduled_date(&self) -> time::Date {
        self.displayed.scheduled_date(reader_tasks::today)
    }
    fn current(&self, reader: &Reader) -> bool {
        task_view(reader).is_some_and(|view| self.owner.matches(view))
            && self.displayed.is_current(reader.tasks_index.as_ref())
    }
    pub(super) fn apply(
        &self,
        reader: &mut Reader,
        change: Change,
        window: &mut Window,
        cx: &mut Context<Reader>,
    ) {
        if !self.current(reader) {
            reader_toast::error(
                "Task view changed. Reopen its date menu before editing.",
                window,
                cx,
            );
            return;
        }
        reader.run_task_change(self.clone(), change, window, cx);
    }
}

impl Reader {
    pub(super) fn apply_task_change(
        &mut self,
        index: Arc<Index>,
        task: Task,
        change: Change,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Preserve the existing direct-action contract: the original displayed
        // source evidence may become valid again after exact Undo. Never replace
        // that evidence with a newer index; FileEditor still checks its revision.
        match TaskAction::from_displayed(self, index, task) {
            Some(action) => action.apply(self, change, window, cx),
            None => reader_toast::error(
                "Task view or recovery storage changed. Refresh before editing.",
                window,
                cx,
            ),
        }
    }

    /// Apply a declarative view `check` action through the same revision-bound,
    /// FileEditor-locked safe-save and Undo toast path as Tasks dashboards.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_view_task_check(
        &mut self,
        index: Arc<Index>,
        task: Task,
        expected_rev: &str,
        checked: bool,
        done: time::Date,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(change) = view_check(&index, &task, expected_rev, checked, done) else {
            reader_toast::error("Task unchanged: The note changed, refresh.", window, cx);
            return;
        };
        self.apply_task_change(index, task, change, window, cx);
    }

    fn run_task_change(
        &mut self,
        action: TaskAction,
        change: Change,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lease = TaskLease::default();
        let observed = action.clone();
        let revoke = lease.clone();
        // The existing Reader notifications revoke queued work before it starts.
        // No new watcher/controller or shared Reader fields are introduced.
        let subscription = cx.observe_self(move |reader, _| {
            if !observed.current(reader) {
                revoke.revoke();
            }
        });
        let on_release = lease.clone();
        let release = cx.on_release(move |_, _| on_release.revoke());
        let drafts = action.owner.drafts_directory();
        #[cfg(any(test, feature = "reader-test-support"))]
        let hooks = test_hooks::take(cx, action.owner.root());
        cx.spawn_in(window, async move |reader, cx| {
            let displayed = action.displayed.clone();
            let root = action.owner.root().to_owned();
            let allowed = lease.clone();
            #[cfg(any(test, feature = "reader-test-support"))]
            let worker_hooks = hooks.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(any(test, feature = "reader-test-support"))]
                    test_hooks::wait_before(&worker_hooks).await;
                    anyhow::ensure!(
                        allowed.is_valid(),
                        "Task view changed before save; nothing was written"
                    );
                    // FileEditor independently locks, validates full-source revision,
                    // refuses dirty recovery and commits via its atomic safe-save API.
                    let (index, task) = displayed.source();
                    let result =
                        task_edit::write::apply_indexed(&root, &drafts, index, task, change);
                    #[cfg(any(test, feature = "reader-test-support"))]
                    test_hooks::wait_after(&worker_hooks).await;
                    result
                })
                .await;
            drop(subscription);
            drop(release);
            let _ = reader.update_in_own_window(cx, |reader, window, cx| {
                let current = lease.is_valid() && action.current(reader);
                #[cfg(any(test, feature = "reader-test-support"))]
                test_hooks::completed(cx, action.owner.root(), &result, current);
                if !current {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(Some(receipt)) => {
                        reader.refresh_task_source(receipt.path(), cx);
                        let weak = cx.weak_entity();
                        let owner = action.owner.clone();
                        reader_toast::push(
                            Notification::new()
                                .message("Task updated")
                                .content(move |_, _, _| {
                                    let reader = weak.clone();
                                    let receipt = receipt.clone();
                                    let owner = owner.clone();
                                    Button::new("task-undo")
                                        .debug_selector(|| "task-undo".into())
                                        .small()
                                        .ghost()
                                        .label("Undo")
                                        .on_click(move |_, window, cx| {
                                            let _ = reader.update(cx, |reader, cx| {
                                                reader.undo_task(
                                                    receipt.clone(),
                                                    owner.clone(),
                                                    window,
                                                    cx,
                                                )
                                            });
                                        })
                                        .into_any_element()
                                }),
                            Some(Duration::from_secs(8)),
                            window,
                            cx,
                        );
                    }
                    Ok(None) => {}
                    Err(error) => {
                        reader_toast::error(format!("Task unchanged: {error}"), window, cx)
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_task_source(&mut self, path: &str, cx: &mut Context<Self>) {
        self.queue_vault_mutation(
            okilum_core::Changes {
                changed: [path.to_owned()].into_iter().collect(),
                ..Default::default()
            },
            cx,
        );
    }

    fn undo_task(
        &mut self,
        receipt: Receipt,
        owner: TaskOwner,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = task_view(self).is_some_and(|view| owner.matches(view));
        #[cfg(any(test, feature = "reader-test-support"))]
        {
            if cx.try_global::<test_hooks::Harness>().is_none() {
                cx.set_global(test_hooks::Harness::default());
            }
            cx.global_mut::<test_hooks::Harness>()
                .undo_requests
                .entry(owner.root().to_owned())
                .or_default()
                .push(current);
        }
        if !current {
            reader_toast::error(
                "Task Undo belongs to the previous Reader view. Its saved source was kept.",
                window,
                cx,
            );
            return;
        }
        let lease = TaskLease::default();
        let revoke = lease.clone();
        let expected = owner.clone();
        let subscription = cx.observe_self(move |reader, _| {
            if !task_view(reader).is_some_and(|view| expected.matches(view)) {
                revoke.revoke();
            }
        });
        let on_release = lease.clone();
        let release = cx.on_release(move |_, _| on_release.revoke());
        let path = receipt.path().to_owned();
        let root = owner.root().to_owned();
        let drafts = owner.drafts_directory();
        let allowed = lease.clone();
        cx.spawn_in(window, async move |reader, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    anyhow::ensure!(
                        allowed.is_valid(),
                        "Task Undo view changed; source was kept"
                    );
                    receipt.undo(&root, &drafts)
                })
                .await;
            drop(subscription);
            drop(release);
            let _ = reader.update_in_own_window(cx, |reader, window, cx| {
                #[cfg(any(test, feature = "reader-test-support"))]
                {
                    if cx.try_global::<test_hooks::Harness>().is_none() {
                        cx.set_global(test_hooks::Harness::default());
                    }
                    cx.global_mut::<test_hooks::Harness>()
                        .undo_results
                        .entry(owner.root().to_owned())
                        .or_default()
                        .push(result.is_ok());
                    cx.notify();
                }
                if !lease.is_valid() || !task_view(reader).is_some_and(|view| owner.matches(view)) {
                    return;
                }
                match result {
                    Ok(()) => {
                        reader.refresh_task_source(&path, cx);
                        reader_toast::transient("Task change undone", window, cx);
                    }
                    Err(error) => {
                        reader_toast::error(format!("Cannot undo task change: {error}"), window, cx)
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(any(test, feature = "reader-test-support"))]
pub(crate) mod test_hooks {
    use super::*;
    #[derive(Clone, Default)]
    pub struct Hooks {
        pub before: Option<async_channel::Receiver<()>>,
        pub after: Option<async_channel::Receiver<()>>,
        pub entered: Option<async_channel::Sender<()>>,
    }
    #[derive(Default)]
    pub struct Harness {
        pub queued: std::collections::HashMap<PathBuf, Hooks>,
        pub results: std::collections::HashMap<PathBuf, Vec<(bool, bool)>>,
        pub undo_results: std::collections::HashMap<PathBuf, Vec<bool>>,
        pub undo_requests: std::collections::HashMap<PathBuf, Vec<bool>>,
    }
    impl Global for Harness {}
    pub(crate) fn take(cx: &mut App, root: &Path) -> Hooks {
        cx.try_global::<Harness>()
            .is_some()
            .then(|| cx.global_mut::<Harness>().queued.remove(root))
            .flatten()
            .unwrap_or_default()
    }
    pub(crate) async fn wait_before(hooks: &Hooks) {
        if let Some(hold) = &hooks.before {
            if let Some(entered) = &hooks.entered {
                let _ = entered.try_send(());
            }
            let _ = hold.recv().await;
        }
    }
    pub(crate) async fn wait_after(hooks: &Hooks) {
        if let Some(hold) = &hooks.after {
            if let Some(entered) = &hooks.entered {
                let _ = entered.try_send(());
            }
            let _ = hold.recv().await;
        }
    }
    pub(crate) fn completed(
        cx: &mut App,
        root: &Path,
        result: &anyhow::Result<Option<Receipt>>,
        current: bool,
    ) {
        if cx.try_global::<Harness>().is_none() {
            cx.set_global(Harness::default());
        }
        cx.global_mut::<Harness>()
            .results
            .entry(root.into())
            .or_default()
            .push((result.is_ok(), current));
    }
}
