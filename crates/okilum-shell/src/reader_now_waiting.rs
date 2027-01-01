//! «Waiting for me» in Now (#2346): pending manager questions read from T3.
//! Rows come only from T3's pending-request list of each project's bound
//! manager thread, never from file times or activity; activity only orders
//! them, like the projects in progress. Reads run only while Now
//! is enabled, are dropped when the vault, Now or a newer read supersedes them,
//! and never write to the vault.
use super::*;
pub(super) use okilum_shell_kit::now_waiting::{feed_id, Waiting};
use okilum_shell_kit::now_waiting_ui::{self as ui, WaitingRow};
use okilum_t3::projects::waiting::{self, Answers, Read, Source};
use std::collections::BTreeMap;

impl Reader {
    /// Render-time start of Now's first Waiting read for this vault (#3492):
    /// project manifests are discovered once if no picker has done it yet, and
    /// discovery then calls [`Self::refresh_waiting`]. Later reads stay on the
    /// explicit triggers below.
    pub(super) fn ensure_now_waiting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.showing_now_feed()
            || !reader_features::enabled(reader_features::Feature::Agents, cx)
            || self.waiting.root() == self.vault_root
        {
            return;
        }
        if self.project_navigation.discovered {
            self.refresh_waiting(window, cx);
        } else if self.waiting.request_discovery(&self.vault_root) {
            let generation = self.project_navigation.generation;
            okilum_shell_project::reader_project_navigation::discover_projects(
                self, generation, window, cx,
            );
        }
    }

    /// One read of every bound manager's pending questions while Now is the
    /// shown view. Called on project discovery, Rescan and showing Now; there
    /// is no poller, and Tree or a disabled Now never contacts T3 for it.
    pub(super) fn refresh_waiting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.showing_now_feed()
            || !reader_features::enabled(reader_features::Feature::Agents, cx)
            || !self.project_navigation.discovered
        {
            return;
        }
        let projects = self.project_navigation.discovery.projects.clone();
        let root = self.vault_root.clone();
        let titles = projects
            .iter()
            .map(|project| {
                let path = project
                    .folder
                    .strip_prefix(&root)
                    .map(|path| path.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_else(|_| project.name.clone());
                (
                    project.folder.clone(),
                    okilum_core::workbench::short_project_name(&path, &project.name),
                )
            })
            .collect();
        let sources = waiting::sources(&projects);
        let (generation, permit) = self.waiting.begin(&root, titles);
        cx.notify();
        if sources.is_empty() {
            self.waiting.gateways.clear();
            let at = reader_sidebar::now();
            let label = reader_workbench::shown_time(at);
            self.accept_waiting(&root, generation, BTreeMap::new(), at, label, cx);
            return;
        }
        let state = self.session_directory.clone();
        let answers = Answers::new(state.clone());
        cx.spawn_in(window, async move |this, cx| {
            let gateways = reader_project_navigation::t3_gateways(&this, state, cx)
                .await
                .unwrap_or_default();
            let (reads, at, label, gateways) = cx
                .background_executor()
                .spawn(async move {
                    let mut reads = waiting::read(&sources, &gateways, &permit);
                    answers.mark(&mut reads);
                    let at = reader_sidebar::now();
                    (reads, at, reader_workbench::shown_time(at), gateways)
                })
                .await;
            let _ = this.update_in_own_window(cx, |this, _, cx| {
                if this.accept_waiting(&root, generation, reads, at, label, cx) {
                    this.waiting.gateways = gateways;
                }
            });
        })
        .detach();
    }

    /// Accept a read only for the root and generation that dispatched it,
    /// while Now is still enabled. Returns whether it was accepted.
    pub(super) fn accept_waiting(
        &mut self,
        root: &Path,
        generation: u64,
        reads: BTreeMap<PathBuf, Read>,
        at: u64,
        label: String,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.vault_root != root
            || !self.sidebar.now_enabled()
            || !self.waiting.accept(root, generation, reads, at, label)
        {
            return false;
        }
        cx.notify();
        true
    }

    pub(super) fn confirm_waiting_answer(&mut self, key: (Source, String)) {
        self.waiting.confirm_answer(key);
    }

    /// Open the project whose bound manager thread holds the question. A row
    /// whose question or manager binding is no longer current opens nothing.
    pub(super) fn open_waiting(
        &mut self,
        source: &Source,
        request: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.waiting.root() != self.vault_root {
            return false;
        }
        if request.is_some_and(|id| !self.waiting.contains(source, id)) {
            return false;
        }
        let bound = waiting::sources(&self.project_navigation.discovery.projects)
            .into_iter()
            .any(|(_, current)| current.as_ref() == Ok(source));
        if !bound {
            self.refresh_waiting(window, cx);
            return false;
        }
        self.enter_project_folder(source.folder.clone(), window, cx);
        true
    }

    fn waiting_location(&self, folder: &Path) -> String {
        folder
            .strip_prefix(&self.vault_root)
            .map(|path| path.to_string_lossy().replace(['/', '\\'], " › "))
            .unwrap_or_default()
    }

    /// Title and second line of a question row: the question as T3 states
    /// it, then its project and freshness.
    pub(super) fn waiting_question_lines(&self, row: &waiting::Row) -> (String, String) {
        self.waiting.question_lines(row)
    }

    /// Waiting rows with the projects in progress first, in Now's activity
    /// order; questions of parked or dormant projects stay listed, after the
    /// rest. Stable sorts keep each project's own question order.
    pub(super) fn ordered_waiting(&self) -> waiting::View {
        self.waiting.ordered_view(self.now_rank())
    }

    /// The Waiting for me section, or nothing before the first read of this
    /// vault. Render performs no IO and no formatting of times.
    pub(super) fn render_now_waiting(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let waiting = &self.waiting;
        if waiting.root() != self.vault_root || !waiting.has_read_or_checking() {
            return None;
        }
        let view = self.ordered_waiting();
        let mut status = Vec::new();
        if waiting.checking() {
            status.push("Checking managers…".to_owned());
        }
        if view.partial() {
            status.push(format!(
                "{} of {} sources unavailable",
                view.unavailable.len(),
                view.sources
            ));
        }
        if let Some(at) = view.checked_at {
            status.push(if view.rows.is_empty() && !view.partial() {
                format!("Nothing waiting · checked {}", waiting.time(at))
            } else {
                format!("checked {}", waiting.time(at))
            });
        } else if !waiting.checking() && view.sources == 0 {
            status.push("No project has a manager thread".to_owned());
        }
        let mut rows = Vec::new();
        for row in &view.rows {
            let selector = if row.stale {
                "now-waiting-stale-row"
            } else {
                "now-waiting-row"
            };
            let (title, secondary) = self.waiting_question_lines(row);
            let tooltip = format!(
                "{}\n{}\nManager thread {} · T3 {} / {}\nPending request {}",
                title,
                self.waiting_location(&row.source.folder),
                row.source.thread_id,
                row.source.environment,
                row.source.project_id,
                row.request_id,
            );
            rows.push(WaitingRow {
                selector,
                id: format!(
                    "now-waiting-{}-{}",
                    row.source.folder.display(),
                    row.request_id
                ),
                title,
                secondary,
                tooltip,
                warning: false,
                open: Some((row.source.clone(), Some(row.request_id.clone()))),
            });
        }
        for (source, count) in &view.omitted {
            rows.push(WaitingRow {
                selector: "now-waiting-omitted",
                id: format!("now-waiting-omitted-{}", source.folder.display()),
                title: format!("+{count} more in {}", waiting.title(&source.folder)),
                secondary: "Open the manager thread for the rest".into(),
                tooltip: self.waiting_location(&source.folder),
                warning: false,
                open: Some((source.clone(), None)),
            });
        }
        for unavailable in &view.unavailable {
            let secondary = match unavailable.observed_at {
                Some(at) => format!(
                    "Unavailable · last confirmed {} · {}",
                    waiting.time(at),
                    unavailable.problem
                ),
                None => format!("Unavailable · {}", unavailable.problem),
            };
            rows.push(WaitingRow {
                selector: "now-waiting-unavailable",
                id: format!("now-waiting-unavailable-{}", unavailable.folder.display()),
                title: waiting.title(&unavailable.folder),
                secondary,
                tooltip: format!(
                    "{}\n{}",
                    self.waiting_location(&unavailable.folder),
                    unavailable.problem
                ),
                warning: true,
                open: None,
            });
        }
        let count = view.rows.len() + view.omitted.iter().map(|(_, n)| n).sum::<usize>();
        let heading = self.now_heading("waiting".into(), "WAITING FOR ME".into(), count, false, cx);
        let reader = cx.entity().downgrade();
        Some(ui::render_waiting_section(
            heading,
            self.sidebar.now_collapsed.contains("waiting"),
            status.join(" · "),
            rows,
            Rc::new(move |source, request, window, cx| {
                let _ = reader.update(cx, |this, cx| {
                    this.open_waiting(&source, request.as_deref(), window, cx);
                });
            }),
            cx,
        ))
    }

    /// Live manager questions and unreadable sources for the unified feed.
    /// Vault rows stay in the snapshot; this only overlays T3.
    pub(super) fn feed_live(
        &self,
    ) -> (
        Vec<okilum_core::now_feed::LiveQuestion>,
        Vec<okilum_core::now_feed::LiveProblem>,
    ) {
        if self.waiting.root() != self.vault_root {
            return (Vec::new(), Vec::new());
        }
        self.waiting.feed_live(self.now_rank())
    }
}
