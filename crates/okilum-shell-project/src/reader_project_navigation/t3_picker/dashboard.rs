//! The project dashboard and its read-only T3 conversation view.
use super::manager::ManagerMatch;
use super::*;
use gpui::{Hsla, WeakEntity};
use gpui_component::StyledExt as _;
use okilum_core::agent_skills::{self, Snapshot};
use okilum_core::control_plane::view;
use okilum_core::projects::dashboard::{Blocks, Sources};
use okilum_t3::stream::shell::Thread;
use std::collections::BTreeSet;

mod ai_news;
mod binding;
mod chat;
mod feed;
mod folder;
mod inbox;
pub use inbox::inbox_manager_button;
mod grove;
use grove::{Reading, Source};
#[cfg(test)]
mod grove_loading_tests;
mod ideas;
mod life_today;
#[cfg(test)]
mod project_loading_tests;
#[cfg(test)]
mod read_state_tests;
mod replies;
pub(super) mod template;
#[cfg(test)]
mod test_host;
mod topic;
mod vault_retry;
use chat::Chat;
pub(super) use chat::ManagerDrafts;
pub(super) use replies::topic::TopicReplies;
pub(super) use vault_retry::retry_vault;
use vault_retry::Reread;

/// «Done today»: how many settled one-off T3 sessions are listed and the label
/// of the toggle that shows or hides them. They start collapsed (#3993): topic
/// results stay on top and the raw sessions open behind one toggle.
fn done_sessions(count: usize, expanded: bool) -> (usize, Option<String>) {
    if count == 0 {
        return (0, None);
    }
    let noun = if count == 1 { "session" } else { "sessions" };
    if expanded {
        (count, Some(format!("Hide {count} {noun} ▾")))
    } else {
        (0, Some(format!("{count} {noun} finished today ▸")))
    }
}

#[derive(Default)]
pub(super) struct RulesReread {
    vault_root: Option<PathBuf>,
    saved: BTreeSet<String>,
}

impl RulesReread {
    fn note_saved(&mut self, vault_root: &Path, source: &Path) -> bool {
        if self.vault_root.as_deref() != Some(vault_root) {
            self.saved.clear();
            self.vault_root = Some(vault_root.to_path_buf());
        }
        let relative = match source.strip_prefix(vault_root) {
            Ok(relative) => relative.to_path_buf(),
            Err(_) => {
                let (Ok(root), Ok(path)) = (vault_root.canonicalize(), source.canonicalize())
                else {
                    return false;
                };
                let Ok(relative) = path.strip_prefix(&root) else {
                    return false;
                };
                relative.to_path_buf()
            }
        };
        let path = okilum_core::vault::note_path(&relative);
        if path.is_empty() {
            return false;
        }
        self.saved.insert(path)
    }

    fn matching_layers(
        &self,
        vault_root: &Path,
        layers: &[&okilum_core::agent_rules::Layer],
    ) -> Vec<String> {
        if self.vault_root.as_deref() != Some(vault_root) || self.saved.is_empty() {
            return Vec::new();
        }
        layers
            .iter()
            .map(|layer| okilum_core::vault::note_path(&layer.path))
            .filter(|path| self.saved.contains(path))
            .collect()
    }

    fn mark_sent(&mut self, paths: &[String]) {
        for path in paths {
            self.saved.remove(path);
        }
    }
}

enum RulesRereadStatus {
    Sending { text: String, paths: Vec<String> },
    Sent,
}

#[derive(Default)]
pub(super) struct Dashboard {
    expanded: bool,
    open_expanded: bool,
    chat: Option<Entity<Chat>>,
    reply: Option<Entity<Chat>>,
    question_notice: Option<String>,
    inbox_question: Option<String>,
    inbox_question_notice: Option<&'static str>,
    manager: Option<Entity<Chat>>,
    manager_observation: Option<Subscription>,
    /// The read-only conversation of the template entry selected instead of
    /// `Manager` (`Bugs & Ideas`, a direction owner; #3993), shown in the
    /// right pane in place of the Manager. The Manager chat stays the target
    /// of rules re-reads and topic replies.
    role_pane: Option<(Entity<Chat>, Subscription)>,
    manager_failure: Option<&'static str>,
    manager_choice: bool,
    manager_binding_busy: bool,
    manager_binding_error: Option<String>,
    /// `(entry id, launch title)` of a creation whose reply was lost before
    /// the T3 sign-in or link changed; resolved only by an explicit bind or
    /// forget.
    manager_creation_retained: Option<(String, String)>,
    rules_reread_status: Option<RulesRereadStatus>,
    vault_sources: Option<Sources>,
    vault_blocks: Blocks,
    vault_load: Option<Task<()>>,
    /// The last read did not reach the vault's folder.
    vault_lost: bool,
    vault_retry: Option<vault_retry::Retry>,
    rollup: Option<okilum_core::control_plane::RollupOutcome>,
    rollup_load: Option<Task<()>>,
    /// Launch's queue state (`launch-queue-state/v1`) for Grove's «В работе»;
    /// `None` until read (#3991).
    launch_queue: Option<Vec<okilum_core::project_template::QueueStateItem>>,
    /// Why the last queue read failed; `launch_queue` keeps the read before it.
    launch_queue_error: Option<String>,
    launch_queue_load: Option<Task<()>>,
    ai_news: ai_news::State,
    life_today: life_today::State,
    life_today_clock: Option<Task<()>>,
    ideas: Option<Entity<ideas::IdeasCard>>,
    checkout_root: Option<PathBuf>,
    checkout_rules: Option<okilum_core::agent_rules::RuleStack>,
    checkout_load: Option<Task<()>>,
    folder: folder::Folder,
    /// The control-plane topic open in the reading column (#3578).
    pub(super) topic: Option<String>,
    /// The last «Спросить в теме» notice and the topic it belongs to (#3580).
    topic_notice: Option<(String, String)>,
    /// Keys of items whose «Подробности» block is expanded (#3991).
    pub(super) expanded_details: BTreeSet<String>,
    /// The project template view (#3993).
    template: template::State,
}

impl Dashboard {
    /// Only what was read from the vault, with its loads in flight.
    pub(super) fn vault_part(self) -> Self {
        Self {
            vault_sources: self.vault_sources,
            vault_blocks: self.vault_blocks,
            vault_load: self.vault_load,
            vault_lost: self.vault_lost,
            vault_retry: self.vault_retry,
            rollup: self.rollup,
            rollup_load: self.rollup_load,
            launch_queue: self.launch_queue,
            launch_queue_error: self.launch_queue_error,
            launch_queue_load: self.launch_queue_load,
            ai_news: self.ai_news,
            life_today: self.life_today,
            life_today_clock: self.life_today_clock,
            ideas: self.ideas,
            ..Self::default()
        }
    }

    pub(super) fn toggle_details(&mut self, key: &str) {
        if !self.expanded_details.remove(key) {
            self.expanded_details.insert(key.to_owned());
        }
    }
    pub(super) fn update_local_identity(&self, identity: &okilum_t3::ServerIdentity, cx: &mut App) {
        let role_pane = self.role_pane.as_ref().map(|(chat, _)| chat.clone());
        for chat in [&self.chat, &self.reply, &self.manager, &role_pane]
            .into_iter()
            .flatten()
        {
            chat.update(cx, |chat, cx| chat.update_local_identity(identity, cx));
        }
    }
}

fn new_chat<H: Host>(
    thread: Thread,
    directory: &Directory,
    manager: bool,
    host: WeakEntity<H>,
    cx: &mut Context<Chat>,
) -> Chat {
    let back_host = host.clone();
    let on_back: chat::OnBackFn = Rc::new(move |cx| {
        let _ = back_host.update(cx, |host, cx| {
            host.navigation_mut().t3.dashboard.chat = None;
            cx.notify();
        });
    });
    let on_link_error: chat::OnLinkErrorFn = Rc::new(move |notice, cx| {
        let _ = host.update(cx, |host, cx| {
            host.set_link_notice(notice);
            cx.notify();
        });
    });
    Chat::new(thread, directory, manager, on_back, on_link_error, cx)
}

pub fn reset_t3_dashboard<H: Host>(host: &mut H) {
    host.navigation_mut().t3.dashboard = Dashboard::default();
}

pub fn close_t3_dashboard_chat<H: Host>(host: &mut H) {
    host.navigation_mut().t3.dashboard.chat = None;
}

/// Record a user-saved file in the vault so the active T3 dashboard's Rules
/// card can offer to tell the manager to re-read changed rule layers (#3490).
pub fn note_t3_dashboard_rules_saved<H: Host>(host: &mut H, source: &Path, cx: &mut Context<H>) {
    let vault_root = host.vault_root().to_path_buf();
    let directory = &mut host.navigation_mut().t3;
    if directory.rules_reread.note_saved(&vault_root, source) {
        if matches!(
            directory.dashboard.rules_reread_status,
            Some(RulesRereadStatus::Sent)
        ) {
            directory.dashboard.rules_reread_status = None;
        }
        cx.notify();
    }
}

fn rules_reread_message(paths: &[String]) -> String {
    format!(
        "Rules changed: {}. Re-read them before your next step.",
        paths.join(", ")
    )
}

fn reconcile_rules_reread_send<H: Host>(host: &mut H, cx: &App) {
    let outcome = {
        let directory = &host.navigation().t3;
        let Some(RulesRereadStatus::Sending { text, .. }) =
            &directory.dashboard.rules_reread_status
        else {
            return;
        };
        match &directory.dashboard.manager {
            Some(chat) => chat.read(cx).composer_message_outcome(text, cx),
            None => Some(false),
        }
    };
    match outcome {
        None => {}
        Some(true) => {
            let directory = &mut host.navigation_mut().t3;
            if let Some(RulesRereadStatus::Sending { paths, .. }) =
                directory.dashboard.rules_reread_status.take()
            {
                directory.rules_reread.mark_sent(&paths);
                directory.dashboard.rules_reread_status = Some(RulesRereadStatus::Sent);
            }
        }
        Some(false) => {
            host.navigation_mut().t3.dashboard.rules_reread_status = None;
        }
    }
}

fn send_t3_dashboard_rules_reread<H: Host>(
    host: &mut H,
    paths: &[String],
    window: &mut Window,
    cx: &mut Context<H>,
) {
    if paths.is_empty() {
        return;
    }
    let Some(chat) = host.navigation().t3.dashboard.manager.clone() else {
        return;
    };
    let text = rules_reread_message(paths);
    let sent = chat.update(cx, |chat, cx| chat.send_message(text.clone(), window, cx));
    if sent {
        host.show_dashboard_manager(window, cx);
        host.navigation_mut().t3.dashboard.rules_reread_status = Some(RulesRereadStatus::Sending {
            text,
            paths: paths.to_vec(),
        });
        cx.notify();
    }
}

pub fn sync_t3_dashboard_manager<H: Host>(host: &mut H, cx: &mut Context<H>) {
    host.navigation_mut().t3.update_folder_manager();
    sync_t3_dashboard_vault(host, None, cx);
    replies::prune(host, cx);
    if let Some(chat) = &host.navigation().t3.dashboard.manager {
        let error = chat.read(cx).linked_availability(&host.navigation().t3);
        let retain = error.is_some()
            && !host
                .navigation()
                .t3
                .active_id
                .as_deref()
                .is_some_and(portfolio::is_folder_entry)
            && host.navigation().t3.active_entry().is_none_or(|entry| {
                !matches!(
                    host.navigation().t3.manager_for(entry),
                    ManagerMatch::Conflict { .. } | ManagerMatch::InvalidBinding(_)
                )
            });
        chat.update(cx, |chat, cx| chat.set_peer_error(error, cx));
        if retain {
            return;
        }
    }
    let candidate = {
        let directory = &host.navigation().t3;
        directory
            .active_entry()
            .filter(|_| {
                directory.portfolio_loaded
                    && directory.client.is_some()
                    && !directory.uses_local_manager()
                    && !directory.folder_manager_loading()
            })
            .and_then(|entry| match directory.manager_for(entry) {
                ManagerMatch::Found(thread) => Some(thread.clone()),
                _ => None,
            })
    };
    if let Some(thread) = candidate {
        if host
            .navigation()
            .t3
            .dashboard
            .manager
            .as_ref()
            .is_some_and(|chat| {
                chat.read(cx)
                    .matches_manager(&thread, &host.navigation().t3)
            })
        {
            return;
        }
        let weak = cx.entity().downgrade();
        let state = host.session_directory().map(Path::to_path_buf);
        let chat = {
            let directory = &host.navigation().t3;
            cx.new(|cx| {
                let mut chat = new_chat(thread, directory, true, weak, cx);
                if let Some(state) = &state {
                    let linked_bound = directory.active_entry().is_some_and(|entry| {
                        matches!(directory.portfolio_manager(entry), Ok(Some((_, Some(_)))))
                            || matches!(directory.manager_binding(entry), Some(Ok(_)))
                            || matches!(template::manager_binding(directory, entry), Some(Ok(_)))
                    });
                    chat.enable_composer(state, directory, linked_bound, cx);
                }
                chat
            })
        };
        let observation = cx.observe(&chat, |this: &mut H, _, cx| {
            reconcile_rules_reread_send(this, cx);
            cx.notify();
        });
        let dashboard = &mut host.navigation_mut().t3.dashboard;
        dashboard.manager = Some(chat);
        dashboard.manager_observation = Some(observation);
        dashboard.manager_failure = None;
        host.set_backlinks_panel_open(true);
    } else {
        let directory = &host.navigation().t3;
        let entry = directory.active_entry();
        let failure = if directory.uses_local_manager() || manager_loading(directory, entry) {
            None
        } else {
            Some(manager_fallback_info(directory, entry).title)
        };
        let dashboard = &mut host.navigation_mut().t3.dashboard;
        dashboard.manager = None;
        dashboard.manager_observation = None;
        if let Some(reason) = failure.filter(|reason| dashboard.manager_failure != Some(*reason)) {
            dashboard.manager_failure = Some(reason);
            if let Some(trace) = crate::reader_diagnostics::trace(cx) {
                trace.event(
                    "t3_project_manager_unavailable",
                    serde_json::json!({ "reason": reason }),
                );
            }
        }
    }
}

fn local_checkout_root(vault_root: &Path, entry: &T3Entry) -> Option<PathBuf> {
    if entry.peer.is_some() {
        return None;
    }
    let ws = entry.workspace_root.as_deref()?.trim();
    if ws.is_empty() {
        return None;
    }
    let ws_path = PathBuf::from(ws);
    if !ws_path.is_absolute() || ws_path.starts_with(vault_root) {
        return None;
    }
    Some(ws_path)
}

pub fn sync_t3_dashboard_vault<H: Host>(
    host: &mut H,
    changes: Option<&okilum_core::Changes>,
    cx: &mut Context<H>,
) {
    read_vault(host, changes, Reread::default(), cx);
}

/// Reads the vault sources that `changes` or `reread` name, or all of them for
/// another project, on the background executor.
fn read_vault<H: Host>(
    host: &mut H,
    changes: Option<&okilum_core::Changes>,
    reread: Reread,
    cx: &mut Context<H>,
) {
    folder::sync_folder(host, changes.is_some() || reread.feeds, cx);
    template::sync(host, changes.is_some() || reread.feeds, cx);
    let root = host.vault_root().to_path_buf();
    let directory = &mut host.navigation_mut().t3;
    let sources = directory
        .active_entry()
        .and_then(|entry| entry.vault_folder.as_deref())
        .and_then(|folder| Sources::new(&root, folder));
    let checkout = if sources.is_none() {
        directory
            .active_entry()
            .and_then(|entry| local_checkout_root(&root, entry))
    } else {
        None
    };
    let dashboard = &mut directory.dashboard;
    if dashboard.checkout_root != checkout {
        dashboard.checkout_root = checkout.clone();
        dashboard.checkout_load.take();
        dashboard.checkout_rules = None;
        if let Some(checkout_path) = checkout {
            let vault_root = root.clone();
            let expected = checkout_path.clone();
            dashboard.checkout_load = Some(cx.spawn(async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let inside_vault = vault_root
                            .canonicalize()
                            .ok()
                            .zip(checkout_path.canonicalize().ok())
                            .is_some_and(|(vault, checkout)| checkout.starts_with(&vault));
                        (!inside_vault)
                            .then(|| okilum_core::agent_rules::discover_checkout(&checkout_path))
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    let dashboard = &mut this.navigation_mut().t3.dashboard;
                    if dashboard.checkout_root.as_ref() == Some(&expected) {
                        dashboard.checkout_rules = result;
                        cx.notify();
                    }
                });
            }));
        }
    }
    let scope_changed = dashboard.vault_sources != sources;
    let grove_root = sources
        .as_ref()
        .filter(|sources| sources.is_vault_root())
        .map(|_| root.as_path());
    dashboard.ai_news.sync(
        grove_root,
        reread.feeds || changes.is_some_and(okilum_core::ai_news::changed),
        okilum_core::ai_news::load,
        |host| &mut host.navigation_mut().t3.dashboard.ai_news,
        cx,
    );
    dashboard.life_today.sync(
        grove_root,
        reread.feeds || changes.is_some_and(okilum_core::life_today::changed),
        okilum_core::life_today::load,
        |host| &mut host.navigation_mut().t3.dashboard.life_today,
        cx,
    );
    let ideas_changed = reread.feeds || changes.is_some_and(okilum_core::ideas::changed);
    ideas::sync(&mut dashboard.ideas, grove_root, ideas_changed, cx);
    if scope_changed {
        dashboard.life_today_clock = grove_root.map(|_| life_today::watch_date(cx));
        dashboard.vault_sources = sources.clone();
        dashboard.vault_load.take();
        dashboard.vault_retry.take();
        dashboard.vault_lost = false;
        dashboard.vault_blocks = Blocks::default();
        dashboard.rollup_load.take();
        dashboard.rollup = None;
        dashboard.launch_queue_load.take();
        dashboard.launch_queue = None;
        dashboard.launch_queue_error = None;
    }
    if sources.as_ref().is_some_and(Sources::is_vault_root)
        && (scope_changed
            || reread.queue
            || changes.is_some_and(okilum_core::project_template::queue_state_changed))
    {
        let queue_root = root.clone();
        dashboard.launch_queue_load = Some(cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    okilum_core::project_template::WorkQueue::in_vault(&queue_root)
                        .state_items()
                        .map_err(|error| format!("{error:#}"))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let dashboard = &mut this.navigation_mut().t3.dashboard;
                dashboard.launch_queue_load = None;
                match outcome {
                    Ok(items) => {
                        dashboard.launch_queue = Some(items);
                        dashboard.launch_queue_error = None;
                    }
                    Err(error) => dashboard.launch_queue_error = Some(error),
                }
                vault_retry::after_read(this, false, cx);
                cx.notify();
            });
        }));
    }
    if sources.as_ref().is_some_and(Sources::is_vault_root)
        && (scope_changed
            || reread.rollup
            || changes.is_some_and(okilum_core::control_plane::rollup_changed))
    {
        let rollup_root = root.clone();
        dashboard.rollup_load = Some(cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move { okilum_core::control_plane::load_rollup(&rollup_root) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let dashboard = &mut this.navigation_mut().t3.dashboard;
                dashboard.rollup_load = None;
                dashboard.rollup = Some(outcome);
                vault_retry::after_read(this, false, cx);
                cx.notify();
            });
        }));
    }
    if !scope_changed
        && !reread.blocks
        && !changes.is_some_and(|changes| {
            sources
                .as_ref()
                .is_some_and(|sources| sources.changed(changes))
        })
    {
        return;
    }
    let Some(sources) = sources else {
        return;
    };
    dashboard.vault_load = Some(cx.spawn(async move |this, cx| {
        let result = cx
            .background_executor()
            .spawn(async move { sources.load(&root) })
            .await;
        let _ = this.update(cx, |this, cx| {
            let dashboard = &mut this.navigation_mut().t3.dashboard;
            dashboard.vault_load = None;
            // `rules` is set by every load that reached the vault.
            dashboard.vault_lost = result.rules.is_none();
            let failed = dashboard.blocks_failed();
            let previous = std::mem::take(&mut dashboard.vault_blocks);
            dashboard.vault_blocks = result.after(previous);
            let recovered = failed && !dashboard.blocks_failed();
            if matches!(dashboard.rules_reread_status, Some(RulesRereadStatus::Sent)) {
                dashboard.rules_reread_status = None;
            }
            vault_retry::after_read(this, recovered, cx);
            cx.notify();
        });
    }));
}

pub fn render_t3_dashboard_manager<H: Host>(host: &H, cx: &mut Context<H>) -> Option<AnyElement> {
    let directory = &host.navigation().t3;
    if let Some((chat, _)) = &directory.dashboard.role_pane {
        return Some(chat.clone().into_any_element());
    }
    if let Some(chat) = &directory.dashboard.manager {
        return Some(chat.clone().into_any_element());
    }
    if !directory.uses_local_manager() {
        return Some(render_t3_dashboard_manager_fallback(host, cx));
    }
    None
}

struct ManagerFallback {
    title: &'static str,
    detail: String,
    show_retry: bool,
    show_settings: bool,
    show_open_in_t3: bool,
}

fn manager_fallback_info(directory: &Directory, entry: Option<&T3Entry>) -> ManagerFallback {
    let mut show_retry = false;
    let mut show_settings = false;
    let mut show_open_in_t3 = false;

    let folder = entry.filter(|entry| portfolio::is_folder_entry(&entry.id));
    let connection_error = directory
        .error
        .as_deref()
        .or_else(|| entry.and_then(|entry| directory.thread_error(entry)))
        .or_else(|| folder.and_then(|entry| directory.folder_manager_link_error(entry)));
    let (title, detail) = if let Some(error) = connection_error {
        show_retry = true;
        show_settings = true;
        show_open_in_t3 = entry.is_some_and(|entry| entry.peer.is_some());
        let auth_related = error == "not connected to T3"
            || error.contains("Sign in")
            || error.contains("Pair")
            || error.contains("expired")
            || error.contains("credential")
            || error.contains("signed in")
            || error.contains("revoked")
            || error.contains("HTTP 401")
            || error.contains("HTTP 403");
        let (title, action) = if error == NO_CONNECTION {
            (
                "T3 connection not configured",
                "Open T3 Settings and select a connection.",
            )
        } else if auth_related {
            (
                "T3 authentication required",
                "Check your sign-in and pairing in T3 Settings.",
            )
        } else {
            (
                "T3 connection failed",
                "Check that the T3 server and its linked environments are reachable, then retry.",
            )
        };
        (title, format!("{error} {action}"))
    } else if directory.client.is_none() {
        show_retry = true;
        show_settings = true;
        show_open_in_t3 = entry.is_some();
        (
            "Connect to T3",
            "Pair Okilum with T3 to load the manager thread.".to_owned(),
        )
    } else if let Some(entry) = entry {
        show_open_in_t3 = folder.is_none() || entry.project.appearance.executor_project.is_some();
        let project = linked::raw_project_id(entry);
        match directory.manager_for(entry) {
            ManagerMatch::Unavailable(id) => {
                show_retry = true;
                let scope = if folder.is_some() {
                    "the goal's T3 environment scope".to_owned()
                } else {
                    let project = directory
                        .manager_binding(entry)
                        .and_then(|binding| binding.as_ref().ok())
                        .and_then(|binding| binding.project_id.as_deref())
                        .unwrap_or(project);
                    format!("T3 project {project}")
                };
                (
                    "Manager thread missing",
                    format!("Bound thread {id} did not match in {scope}. Check manager_thread and the T3 environment, then retry."),
                )
            }
            ManagerMatch::InvalidBinding(error) => ("Invalid manager binding", error.to_owned()),
            ManagerMatch::Conflict {
                portfolio,
                manifest,
                manifest_project,
            } => (
                "Conflicting manager bindings",
                format!(
                    "Portfolio: {}. Manifest: {manifest} (project {manifest_project}).",
                    portfolio.unwrap_or("no thread"),
                ),
            ),
            ManagerMatch::Ambiguous => (
                "Multiple manager threads",
                format!(
                    "More than one open pinned or manager-named thread matches T3 project {} ({project}).",
                    entry.project.name
                ),
            ),
            ManagerMatch::None => (
                "No manager thread",
                if folder.is_some() {
                    "No T3 project is available for this goal and no Manager thread is bound. Set manager_thread under this goal in goals.yaml, then retry.".to_owned()
                } else {
                    let rule = if directory.portfolio.is_none() {
                        "No manager binding is set in the project manifest. No open pinned or manager-named thread matched. A portfolio is required to bind a Manager."
                    } else {
                        "No manager binding is set in the portfolio or project manifest."
                    };
                    let environment = entry
                        .peer
                        .as_ref()
                        .or(directory.identity.as_ref())
                        .map_or("the connected environment", |identity| identity.label.as_str());
                    format!("T3 project {} ({project}) on {environment}. {rule}", entry.project.name)
                },
            ),
            ManagerMatch::Found(thread) => (
                "Manager unavailable",
                format!("T3 project {project} matched thread {}, but the conversation could not open.", thread.id),
            ),
        }
    } else {
        show_retry = true;
        show_settings = true;
        (
            "T3 project missing",
            "Check the project in T3, then retry or reopen it from Projects.".to_owned(),
        )
    };

    ManagerFallback {
        title,
        detail,
        show_retry,
        show_settings,
        show_open_in_t3,
    }
}

fn manager_loading(directory: &Directory, entry: Option<&T3Entry>) -> bool {
    directory.loading
        || !directory.portfolio_loaded
        || directory.folder_manager_loading()
        || entry.is_some_and(|entry| {
            directory.linked_project_loading(entry) || template::loading(directory, entry)
        })
}

fn rules_reread_fallback(directory: &Directory, entry: &T3Entry, cx: &App) -> Option<String> {
    if directory.error.is_some()
        || directory.thread_error(entry).is_some()
        || directory.client.is_none()
        || directory.folder_manager_link_error(entry).is_some()
    {
        return Some(manager_fallback_info(directory, Some(entry)).detail);
    }
    if entry.peer.is_some() {
        return Some("Manager is on a linked machine.".to_owned());
    }
    if !matches!(directory.manager_for(entry), ManagerMatch::Found(_)) {
        return Some(manager_fallback_info(directory, Some(entry)).detail);
    }
    match &directory.dashboard.manager {
        Some(chat) => {
            let chat = chat.read(cx);
            if let Some(error) = chat.stream_error() {
                Some(error.to_owned())
            } else if !chat.has_composer() {
                Some("Pair Okilum with T3 to load the manager thread.".to_owned())
            } else {
                None
            }
        }
        None => Some(manager_fallback_info(directory, Some(entry)).detail),
    }
}

fn render_t3_dashboard_manager_fallback<H: Host>(host: &H, cx: &mut Context<H>) -> AnyElement {
    let directory = &host.navigation().t3;
    let palette = okilum_shell_kit::brand::palette(cx);
    let entry = directory.active_entry();
    if manager_loading(directory, entry) {
        return div()
            .p_4()
            .text_sm()
            .text_color(palette.text_muted)
            .child("Loading manager…")
            .into_any_element();
    }

    let ManagerFallback {
        title,
        detail,
        show_retry,
        show_settings,
        show_open_in_t3,
    } = manager_fallback_info(directory, entry);

    v_flex()
        .id("t3-manager-fallback")
        .size_full()
        .p_4()
        .gap_3()
        .child(div().text_sm().font_semibold().child(title))
        .child(div().text_sm().text_color(palette.text_muted).child(detail))
        .children(entry.and_then(|entry| binding::controls(host, entry, cx)))
        .child(
            h_flex()
                .gap_2()
                .flex_wrap()
                .when(show_retry, |row| {
                    row.child(
                        Button::new("t3-manager-fallback-retry")
                            .small()
                            .outline()
                            .label("Retry")
                            .on_click(cx.listener(|this: &mut H, _, _, cx| {
                                retry_t3_picker(this, cx);
                            })),
                    )
                })
                .when(show_open_in_t3, |row| {
                    row.child(
                        Button::new("t3-manager-fallback-open")
                            .small()
                            .outline()
                            .label("Open in T3 ↗")
                            .on_click(cx.listener(|this: &mut H, _, _, cx| {
                                open_t3_project_in_desktop(this, cx);
                            })),
                    )
                })
                .when(show_settings, |row| {
                    row.child(
                        Button::new("t3-manager-fallback-settings")
                            .small()
                            .ghost()
                            .label("T3 Settings")
                            .on_click(cx.listener(|this: &mut H, _, _, cx| {
                                this.open_t3_settings(cx);
                            })),
                    )
                }),
        )
        .into_any_element()
}

/// The Grove root Пульт is a portfolio overview: without a bound Manager it
/// shows no Manager pane at all (no empty «No manager thread» column, no
/// «Create manager thread»). The saved panel layout is not changed.
pub fn hides_t3_dashboard_manager<H: Host>(host: &H) -> bool {
    let directory = &host.navigation().t3;
    viewing_t3_dashboard(host)
        && directory.dashboard.manager.is_none()
        && directory.active_entry().is_some_and(|entry| {
            entry.vault_folder.as_deref() == Some(host.vault_root())
                && matches!(directory.manager_for(entry), ManagerMatch::None)
        })
}

pub fn has_t3_dashboard_manager<H: Host>(host: &H) -> bool {
    host.navigation().t3.dashboard.manager.is_some()
}

pub fn viewing_t3_dashboard<H: Host>(host: &H) -> bool {
    let nav = host.navigation();
    nav.section == Section::Reader && nav.dashboard_visible && nav.t3.active_id.is_some()
}

pub fn render_t3_dashboard<H: Host>(
    host: &H,
    window: &mut Window,
    cx: &mut Context<H>,
) -> AnyElement {
    let nav = host.navigation();
    let directory = &nav.t3;
    if directory.active_id.is_none() {
        return div().into_any_element();
    }
    let entry = directory.active_entry();
    let content = if let Some(chat) = &directory.dashboard.chat {
        chat.clone().into_any_element()
    } else if let Some(topic) = directory.dashboard.topic.clone() {
        topic::render_topic(host, &topic, window, cx)
    } else if entry.is_some_and(|entry| directory.linked_project_loading(entry)) {
        div().p_6().child("Loading…").into_any_element()
    } else if let Some(entry) = entry {
        render_t3_overview(host, entry, cx)
    } else {
        div().p_6().child("Project unavailable").into_any_element()
    };
    v_flex()
        .size_full()
        .min_w_0()
        .min_h_0()
        .children(inbox::draft_row(host, cx))
        .child(div().flex_1().min_h_0().child(content))
        .into_any_element()
}

fn render_t3_overview<H: Host>(host: &H, entry: &T3Entry, cx: &mut Context<H>) -> AnyElement {
    let directory = &host.navigation().t3;
    let blocks = &directory.dashboard.vault_blocks;
    let palette = okilum_shell_kit::brand::palette(cx);
    let is_grove = entry.vault_folder.as_deref() == Some(host.vault_root());
    // Grove: «Нужно от меня» and «В работе» right under the header, above
    // the day plan and news, so new decisions and current work are on the
    // first screen of a laptop (#3582).
    let (first, overview) = if is_grove {
        let cards = grove::cards(host, entry, cx);
        (cards.first, cards.rest)
    } else {
        (Vec::new(), project_cards(host, entry, cx))
    };
    let rules_card = if let Some(rules) = entry.vault_folder.as_ref().and(blocks.rules.as_ref()) {
        Some(rules_card::<H>(host, entry, rules, cx))
    } else if let Some(peer) = entry.peer.as_ref() {
        Some(linked_rules_card::<H>(&peer.label, cx))
    } else if let (Some(checkout), Some(rules)) = (
        directory.dashboard.checkout_root.as_ref(),
        directory.dashboard.checkout_rules.as_ref(),
    ) {
        Some(checkout_rules_card(host, checkout, rules, cx))
    } else {
        None
    };
    let skills_card = entry
        .vault_folder
        .as_ref()
        .and(blocks.skills.as_ref())
        .map(|skills| skills_card(host, skills, cx));
    div()
        .id("t3-project-overview")
        .size_full()
        .overflow_y_scroll()
        .child(
            // The mockup fills the space left of the Manager pane; the cap only
            // keeps lines readable on very wide windows.
            v_flex()
                .w_full()
                .max_w(px(1600.))
                .px_6()
                .py_5()
                .gap_3()
                .child(t3_project_header(host, entry, cx))
                .when(!first.is_empty(), |view| {
                    view.child(div().grid().grid_cols(2).gap_3().w_full().children(first))
                })
                .children(template::render(host, entry, cx))
                .when(is_grove, |view| {
                    view.child(life_today::render(
                        host,
                        &directory.dashboard.life_today,
                        cx,
                    ))
                    .child(ai_news::render(
                        host,
                        &directory.dashboard.ai_news,
                        cx,
                    ))
                })
                .children(folder::render_folder_offer(host, cx))
                .when_some(directory.thread_error(entry), |view, error| {
                    view.child(
                        div()
                            .text_sm()
                            .text_color(palette.text_muted)
                            .child(format!("Threads unavailable · {error}")),
                    )
                })
                .when_some(blocks.goal.as_ref(), |view, goal| {
                    view.child(
                        div()
                            .text_sm()
                            .text_color(palette.text_muted)
                            .text_ellipsis()
                            .child(format!("Stage goal (from @index.md): {goal}")),
                    )
                })
                .when(!blocks.builds.is_empty(), |view| {
                    view.child(builds_row(host, blocks, cx))
                })
                .child(
                    div()
                        .grid()
                        .grid_cols(2)
                        .gap_3()
                        .w_full()
                        .children(overview)
                        .when_some(rules_card, |grid, rules| {
                            grid.child(
                                v_flex()
                                    .min_w_0()
                                    .gap_3()
                                    .child(rules)
                                    .children(skills_card),
                            )
                        }),
                ),
        )
        .into_any_element()
}

const QUESTIONS_EARLIER_KEY: &str = "t3-questions-earlier";

fn project_cards<H: Host>(host: &H, entry: &T3Entry, cx: &mut Context<H>) -> Vec<gpui::Div> {
    let directory = &host.navigation().t3;
    let blocks = &directory.dashboard.vault_blocks;
    let palette = okilum_shell_kit::brand::palette(cx);
    let threads: Vec<_> = directory.threads_for(entry).collect();
    let manager = directory.manager_for(entry).thread_id();
    let threads_read = Reading::threads(directory.project_threads_complete(entry));
    let activity_loading =
        threads_read == Reading::Loading || manager_loading(directory, Some(entry));
    let activity_unavailable = directory.error.is_some()
        || threads_read != Reading::Done
        || (portfolio::is_folder_entry(&entry.id)
            && entry.project.appearance.executor_project.is_none());
    let now = chrono::Local::now();
    // The Manager's own question is answered in the Manager panel; the block
    // lists it under Running now, as in the mockup.
    // Only when the Manager panel can show the request form; otherwise
    // (linked machine, no session) the Manager stays in Waiting for you with
    // its Open in T3 action.
    let manager_answers_here = replies::can_reply(host, entry);
    let Buckets {
        waiting,
        failed,
        running,
        open,
    } = buckets(&threads, manager, manager_answers_here);
    let children = |id: &str| {
        threads
            .iter()
            .filter(|thread| thread.parent() == Some(id) && !thread.is_settled())
            .count()
    };
    let mut done: Vec<_> = threads
        .iter()
        .copied()
        .filter(|thread| {
            thread.is_settled()
                && thread
                    .settled_at
                    .as_deref()
                    .and_then(parse_date)
                    .is_some_and(|settled| {
                        settled.with_timezone(&chrono::Local).date_naive() == now.date_naive()
                    })
        })
        .collect();
    done.sort_by_key(|thread| std::cmp::Reverse(thread.settled_at.as_deref().and_then(parse_date)));

    let expanded = directory.dashboard.expanded;
    let (visible, done_toggle) = done_sessions(done.len(), expanded);
    let fold = topic::fold(host);
    // Also without a topic, so an unreadable log is named (#4233).
    let topic_waiting = blocks
        .control_plane
        .as_ref()
        .map_or_else(Vec::new, |fold| topic::waiting_rows::<H>(fold, cx));
    let items_read = vault_reading(host, entry);
    let questions_read = if blocks.questions_unread {
        Reading::Failed(Source::Questions)
    } else {
        Reading::Done
    };
    let waiting_read = match items_read {
        Reading::Loading => Reading::Loading,
        // Its first row already names an unreadable log.
        _ => questions_read.and(threads_read),
    };
    let topic_done = fold.map_or_else(Vec::new, |fold| topic::done_rows::<H>(fold, cx));
    let has_waiting = blocks
        .questions
        .as_ref()
        .is_some_and(|q| !q.items.is_empty())
        || !topic_waiting.is_empty()
        || !waiting.is_empty()
        || !failed.is_empty()
        || !blocks.reviews.is_empty();

    let waiting_card = card(
        "Waiting for you",
        if fold.is_some() {
            "topics + questions + waiting threads"
        } else {
            "questions + waiting threads"
        },
        cx,
    )
    .children(topic_waiting)
    .when_some(blocks.questions.as_ref(), |card, questions| {
            card.children(questions.items.iter().enumerate().map(|(index, title)| {
                replies::question_row::<H>(index, title, &questions.path, cx)
            }))
        })
        .when_some(
            directory.dashboard.question_notice.clone(),
            |card, notice| card.child(div().text_sm().text_color(palette.text_muted).child(notice)),
        )
        .children(
            waiting
                .into_iter()
                .map(|thread| replies::waiting_row(host, entry, thread, now, cx)),
        )
        .children(
            failed
                .into_iter()
                .map(|thread| failed_row::<H>(thread, now, cx)),
        )
        .children(
            blocks
                .reviews
                .iter()
                .enumerate()
                .map(|(index, note)| review_row(host, index, &note.title, &note.path, cx)),
        )
        .children(read_state(
            "Waiting for you",
            waiting_read,
            has_waiting,
            (
                "Nothing is waiting for you.",
                "Open questions from ops/oleg-questions.md and T3 threads that ask for your input appear here.",
            ),
            cx,
        ))
        // Lines the manager already marked answered or closed stay out
        // of the first screen (#3582), one click away.
        .when_some(
            blocks
                .questions
                .as_ref()
                .filter(|questions| !questions.earlier.is_empty()),
            |card, questions| {
                let open = directory
                    .dashboard
                    .expanded_details
                    .contains(QUESTIONS_EARLIER_KEY);
                card.child(topic::earlier_toggle::<H>(
                    QUESTIONS_EARLIER_KEY.to_owned(),
                    questions.earlier.len(),
                    ("answered question", "answered questions"),
                    open,
                    cx,
                ))
                .when(open, |card| {
                    card.children(questions.earlier.iter().map(|title| {
                        replies::answered_question_row::<H>(title, cx)
                    }))
                })
            },
        );

    let running_card = card("Running now", "project threads in T3", cx)
        .children(running.iter().map(|(thread, child)| {
            let manager_row = Some(thread.id.as_str()) == manager;
            t3_thread_row::<H>(
                thread,
                RowKind::Running {
                    child: *child,
                    children: manager_row.then(|| children(&thread.id)),
                },
                now,
                cx,
            )
        }))
        .when(!open.is_empty(), |card| {
            let open_expanded = directory.dashboard.open_expanded;
            card.child(
                div()
                    .id("t3-open-threads")
                    .text_sm()
                    .text_color(palette.text_muted)
                    .cursor_pointer()
                    .hover(|row| row.text_color(palette.text))
                    .child(format!(
                        "Open threads ({}) {}",
                        open.len(),
                        if open_expanded { "▾" } else { "▸" }
                    ))
                    .on_click(cx.listener(|this: &mut H, _, _, cx| {
                        let dashboard = &mut this.navigation_mut().t3.dashboard;
                        dashboard.open_expanded = !dashboard.open_expanded;
                        cx.notify();
                    })),
            )
            .when(open_expanded, |card| {
                card.children(
                    open.iter()
                        .map(|thread| t3_thread_row::<H>(thread, RowKind::Open, now, cx)),
                )
            })
        })
        .when(!done.is_empty(), |card| {
            card.child(
                h_flex()
                    .id("t3-running-finished")
                    .gap_2()
                    .pt_1()
                    .text_sm()
                    .text_color(palette.text_muted)
                    .cursor_pointer()
                    .hover(|row| row.text_color(palette.text))
                    .child(dot(palette.border_subtle))
                    .child(format!(
                        "{} {} finished today ▸",
                        done.len(),
                        if done.len() == 1 { "thread" } else { "threads" }
                    ))
                    .on_click(cx.listener(|this: &mut H, _, _, cx| {
                        let dashboard = &mut this.navigation_mut().t3.dashboard;
                        dashboard.expanded = !dashboard.expanded;
                        cx.notify();
                    })),
            )
        })
        .when(
            running.is_empty() && open.is_empty() && done.is_empty(),
            |card| {
                let (title, detail) = if activity_loading {
                    ("Loading T3 activity…", "")
                } else if activity_unavailable {
                    (
                        "T3 activity unavailable.",
                        "See the Manager panel for details.",
                    )
                } else {
                    (
                        "No threads are running.",
                        "Threads this project runs in T3 appear here with their PRs and checks.",
                    )
                };
                card.child(empty(title, detail, cx))
            },
        );

    let done_empty = done.is_empty() && topic_done.is_empty();
    let done_card = card(
        "Done today",
        if fold.is_some() {
            "topic results + settled threads"
        } else {
            "settled threads + merged PRs"
        },
        cx,
    )
    .children(topic_done)
    .when_some(done_toggle, |card, label| {
        card.child(
            div()
                .id("t3-done-more")
                .text_sm()
                .text_color(palette.text_muted)
                .cursor_pointer()
                .hover(|row| row.text_color(palette.text))
                .child(label)
                .on_click(cx.listener(|this: &mut H, _, _, cx| {
                    let dashboard = &mut this.navigation_mut().t3.dashboard;
                    dashboard.expanded = !dashboard.expanded;
                    cx.notify();
                })),
        )
    })
    .children(
        done.iter()
            .take(visible)
            .map(|thread| t3_thread_row::<H>(thread, RowKind::Done, now, cx)),
    )
    .children(read_state(
        "Done today",
        items_read.and(threads_read),
        !done_empty,
        (
            "Nothing finished today yet.",
            "Threads settled today and their merged PRs appear here.",
        ),
        cx,
    ));

    let notes_card = if let Some(fold) = fold {
        topic::topics_card::<H>(fold, &directory.dashboard.expanded_details, cx)
    } else {
        recent_notes_card(host, entry, now, cx)
    };
    vec![waiting_card, running_card, done_card, notes_card]
}

fn recent_notes_card<H: Host>(
    host: &H,
    entry: &T3Entry,
    now: chrono::DateTime<chrono::Local>,
    cx: &mut Context<H>,
) -> gpui::Div {
    let blocks = &host.navigation().t3.dashboard.vault_blocks;
    if let Some(folder) = entry.vault_folder.as_deref() {
        let today = now.date_naive();
        card("Notes", "project folder + log", cx)
            .children(blocks.notes.iter().enumerate().map(|(index, note)| {
                let date = note.modified.map(|modified| {
                    let date = chrono::DateTime::<chrono::Local>::from(modified).date_naive();
                    if date == today {
                        "today".to_string()
                    } else if Some(date) == today.pred_opt() {
                        "yesterday".to_string()
                    } else {
                        date.format("%d.%m").to_string()
                    }
                });
                t3_dashboard_note_row(
                    host,
                    format!("t3-recent-{index}"),
                    &note.title,
                    &note.path,
                    date,
                    cx,
                )
            }))
            .children(read_state(
                "Notes",
                match vault_reading(host, entry) {
                    // `rules` is set by every load that reached the vault.
                    Reading::Failed(_) if blocks.rules.is_none() => Reading::Failed(Source::Folder),
                    Reading::Failed(_) => Reading::Done,
                    reading => reading,
                },
                !blocks.notes.is_empty(),
                (
                    "No notes yet.",
                    "Notes from the project's vault folder and its log appear here, newest first.",
                ),
                cx,
            ))
            .child(h_flex().child(t3_dashboard_files(
                host,
                "t3-project-all-notes",
                "All project notes → Files",
                folder,
                cx,
            )))
    } else {
        // A T3 project without a vault folder: say why the vault blocks are
        // missing and where to fix it, instead of an empty card.
        card("Notes", "project folder + log", cx)
            .child(empty(
                "No vault folder for this project.",
                "Notes, questions, the stage goal and builds come from the project's folder in the vault. Add that folder to the project's tracked folders in T3.",
                cx,
            ))
            .child(
                h_flex().pt_1().child(
                    Button::new("t3-notes-open-in-t3")
                        .small()
                        .outline()
                        .label("Open in T3 ↗")
                        .on_click(cx.listener(|this: &mut H, _, _, cx| {
                            open_t3_project_in_desktop(this, cx);
                        })),
                ),
            )
    }
}

/// The instruction stack an agent of this project loads (#3488), outermost
/// first, the same layers and totals as the Rules tab (#1590). Provider
/// candidates and repeated sources are left out; a row opens its file.
fn rules_card<H: Host>(
    host: &H,
    entry: &T3Entry,
    rules: &okilum_core::agent_rules::RuleStack,
    cx: &mut Context<H>,
) -> gpui::Div {
    use okilum_core::agent_rules::Provenance;
    let palette = okilum_shell_kit::brand::palette(cx);
    let mut seen = BTreeSet::new();
    let layers: Vec<_> = rules
        .layers
        .iter()
        .filter(|layer| layer.provenance != Provenance::Alternative)
        .filter(|layer| seen.insert(layer.path.clone()))
        .collect();
    let source = format!(
        "≈{} tokens · {} {}",
        rules.approximate_tokens(),
        layers.len(),
        if layers.len() == 1 { "file" } else { "files" }
    );
    let directory = &host.navigation().t3;
    let offer = (!directory.uses_local_manager())
        .then(|| match &directory.dashboard.rules_reread_status {
            Some(RulesRereadStatus::Sent) => Some(
                div()
                    .id("t3-rules-reread-sent")
                    .pt_1()
                    .text_sm()
                    .text_color(palette.success)
                    .child("Sent")
                    .into_any_element(),
            ),
            Some(RulesRereadStatus::Sending { .. }) => Some(
                h_flex()
                    .pt_1()
                    .child(
                        Button::new("t3-rules-reread-sending")
                            .small()
                            .outline()
                            .disabled(true)
                            .label("Sending…"),
                    )
                    .into_any_element(),
            ),
            None => {
                let changed = directory
                    .rules_reread
                    .matching_layers(host.vault_root(), &layers);
                if changed.is_empty() {
                    None
                } else if let Some(reason) = rules_reread_fallback(directory, entry, cx) {
                    Some(
                        v_flex()
                            .id("t3-rules-reread-fallback")
                            .pt_1()
                            .gap_2()
                            .child(div().text_sm().text_color(palette.text_muted).child(reason))
                            .child(
                                h_flex().child(
                                    Button::new("t3-rules-open-in-t3")
                                        .small()
                                        .outline()
                                        .label("Open in T3 ↗")
                                        .on_click(cx.listener(|this: &mut H, _, _, cx| {
                                            open_t3_project_in_desktop(this, cx);
                                        })),
                                ),
                            )
                            .into_any_element(),
                    )
                } else {
                    let loading = directory
                        .dashboard
                        .manager
                        .as_ref()
                        .is_some_and(|chat| chat.read(cx).is_loading());
                    Some(
                        h_flex()
                            .pt_1()
                            .child(
                                Button::new("t3-rules-reread")
                                    .small()
                                    .outline()
                                    .disabled(loading)
                                    .label("Tell the manager to re-read rules")
                                    .on_click(cx.listener(move |this: &mut H, _, window, cx| {
                                        send_t3_dashboard_rules_reread(this, &changed, window, cx);
                                    })),
                            )
                            .into_any_element(),
                    )
                }
            }
        })
        .flatten();
    card("Rules", source, cx)
        .children(
            rules
                .agents_fallback_warnings()
                .into_iter()
                .map(|(_, warning)| div().text_sm().text_color(palette.warning).child(warning)),
        )
        .children(layers.iter().enumerate().map(|(index, layer)| {
            let path = okilum_core::vault::note_path(&layer.path);
            let size = if layer.source.is_some() {
                format!("≈{} tok", layer.approximate_tokens())
            } else {
                "unreadable".to_owned()
            };
            t3_dashboard_note_row(host, format!("t3-rules-{index}"), &path, &path, Some(size), cx)
        }))
        .children(offer)
        .when(layers.is_empty(), |card| {
            card.child(empty(
                "No agent instruction files.",
                "@AgentContract.md and every AGENTS.md from the vault root down to the project folder appear here, with what they cost an agent in tokens.",
                cx,
            ))
        })
}

fn checkout_rule_label(layer: &okilum_core::agent_rules::Layer) -> String {
    let path = okilum_core::vault::note_path(&layer.path);
    if layer.shims.is_empty() {
        path
    } else {
        let shims = layer
            .shims
            .iter()
            .map(|shim| okilum_core::vault::note_path(shim))
            .collect::<Vec<_>>()
            .join(", ");
        format!("{shims} → {path}")
    }
}

fn checkout_rules_card<H: Host>(
    host: &H,
    checkout: &Path,
    rules: &okilum_core::agent_rules::RuleStack,
    cx: &mut Context<H>,
) -> gpui::Div {
    use okilum_core::agent_rules::Provenance;
    let palette = okilum_shell_kit::brand::palette(cx);
    let mut seen = BTreeSet::new();
    let layers: Vec<_> = rules
        .layers
        .iter()
        .filter(|layer| layer.provenance != Provenance::Alternative)
        .filter(|layer| seen.insert(layer.path.clone()))
        .collect();
    let source = format!(
        "≈{} tokens · {} {}",
        rules.approximate_tokens(),
        layers.len(),
        if layers.len() == 1 { "file" } else { "files" }
    );
    card("Rules", source, cx)
        .children(rules.diagnostics.iter().map(|diagnostic| {
            div()
                .text_sm()
                .text_color(palette.warning)
                .child(diagnostic.clone())
        }))
        .children(layers.iter().enumerate().map(|(index, layer)| {
            let label = checkout_rule_label(layer);
            let size = if layer.source.is_some() {
                format!("≈{} tok", layer.approximate_tokens())
            } else {
                "unreadable".to_owned()
            };
            let checkout = checkout.to_path_buf();
            let relative = layer.path.clone();
            let preview = checkout.join(&relative);
            let preview_path = preview.strip_prefix(host.vault_root()).unwrap_or(&preview);
            let row = h_flex()
                .id(SharedString::from(format!("t3-checkout-rules-{index}")))
                .w_full()
                .gap_2()
                .py(px(5.))
                .cursor_pointer()
                .hover(|row| row.text_color(palette.link))
                .child(div().flex_1().min_w_0().text_ellipsis().child(label.clone()))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(palette.text_muted)
                        .child(size),
                )
                .on_click(cx.listener(move |this: &mut H, _, window, cx| {
                    match okilum_core::agent_rules::open_checkout_source(&checkout, &relative) {
                        Ok(path) => this.open_outside_file(&path, window, cx),
                        Err(error) => {
                            this.set_link_notice(format!("Could not open rule: {error}"));
                            cx.notify();
                        }
                    }
                }));
            host.dashboard_note_preview(row, &okilum_core::vault::note_path(preview_path), label)
        }))
        .when(layers.is_empty() && rules.diagnostics.is_empty(), |card| {
            card.child(empty(
                "No checkout instruction files.",
                "AGENTS.md, CLAUDE.md, .claude/CLAUDE.md, CLAUDE.local.md and GEMINI.md at the workspace root appear here, with what they cost an agent in tokens.",
                cx,
            ))
        })
}

fn linked_rules_card<H: Host>(machine: &str, cx: &mut Context<H>) -> gpui::Div {
    let machine = machine.trim();
    let title = if machine.is_empty() {
        "Rules live on a linked machine".to_owned()
    } else {
        format!("Rules live on {machine}")
    };
    let palette = okilum_shell_kit::brand::palette(cx);
    card("Rules", "", cx)
        .child(
            v_flex()
                .gap_1()
                .py(px(5.))
                .child(div().text_sm().child(title))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(palette.text_muted)
                        .child(
                        "Open the project in T3 to inspect or edit checkout rules on that machine.",
                    ),
                ),
        )
        .child(
            h_flex().pt_1().child(
                Button::new("t3-rules-linked-open-in-t3")
                    .small()
                    .outline()
                    .label("Open in T3 ↗")
                    .on_click(cx.listener(|this: &mut H, _, _, cx| {
                        open_t3_project_in_desktop(this, cx);
                    })),
            ),
        )
}

fn skills_card<H: Host>(host: &H, snapshot: &Snapshot, cx: &mut Context<H>) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    card("Skills", "", cx)
        .children(snapshot.diagnostics.iter().map(|diagnostic| {
            div()
                .text_sm()
                .text_color(palette.warning)
                .child(diagnostic.clone())
        }))
        .children(snapshot.skills.iter().enumerate().map(|(index, skill)| {
            let source = skill.source.clone();
            let tag = pill(skill.provider.folder(), Tone::Neutral, cx);
            let description = skill.description.lines().next().map(str::to_owned);
            let row = item_row(Some(tag), skill.name.clone(), description, cx)
                .id(("t3-skill", index))
                .cursor_pointer()
                .hover(|row| row.text_color(palette.link))
                .on_click(cx.listener(move |host: &mut H, _, window, cx| {
                    match agent_skills::open_source(host.vault_root(), &source) {
                        Ok(path) => {
                            host.open_dashboard_note(
                                &okilum_core::vault::note_path(&path),
                                window,
                                cx,
                            );
                        }
                        Err(error) => {
                            host.set_link_notice(format!("Could not open skill: {error}"));
                            cx.notify();
                        }
                    }
                }));
            host.dashboard_note_preview(
                row,
                &okilum_core::vault::note_path(&skill.source),
                skill.name.clone(),
            )
        }))
        .when(
            snapshot.skills.is_empty() && snapshot.diagnostics.is_empty(),
            |card| {
                card.child(empty(
                    "No project skills found.",
                    "Skills in .agents/skills and .claude/skills appear here.",
                    cx,
                ))
            },
        )
}

/// A dashboard block with an uppercase title
/// and, on the right, where its rows come from.
fn card<H: Host>(
    title: &'static str,
    source: impl Into<SharedString>,
    cx: &mut Context<H>,
) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    v_flex()
        .min_w_0()
        .gap_1()
        .px(px(14.))
        .py(px(12.))
        .rounded(px(8.))
        .border_1()
        .border_color(palette.border_subtle)
        .bg(palette.surface)
        .child(
            h_flex()
                .mb_1()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.))
                        .font_semibold()
                        .text_color(palette.text_muted)
                        .child(title.to_uppercase()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(palette.text_muted)
                        .child(source.into()),
                ),
        )
}

/// The vault read behind the dashboard of `entry`. A project without a folder
/// in this vault has nothing to read there.
fn vault_reading<H: Host>(host: &H, entry: &T3Entry) -> Reading {
    let in_vault = entry
        .vault_folder
        .as_deref()
        .is_some_and(|folder| Sources::new(host.vault_root(), folder).is_some());
    let blocks = &host.navigation().t3.dashboard.vault_blocks;
    if in_vault {
        Reading::items(blocks.control_plane.as_ref())
    } else {
        Reading::Done
    }
}

/// What `card` says next to its rows (#4233): that they are being read, that a
/// read failed or, only after a completed read without rows, `nothing`.
fn read_state<H: Host>(
    card: &'static str,
    reading: Reading,
    has_rows: bool,
    nothing: (&'static str, &'static str),
    cx: &mut Context<H>,
) -> Option<gpui::Div> {
    let (state, (title, detail)) = match reading {
        Reading::Done if has_rows => return None,
        Reading::Done => ("empty", nothing),
        Reading::Loading => ("loading", ("Loading…", "")),
        Reading::Failed(source) => (
            "failed",
            match source {
                Source::Items => (
                    "The item logs could not be read.",
                    "Results may be missing here. «Waiting for you» names the log.",
                ),
                Source::Threads => (
                    "T3 activity unavailable.",
                    "See the Manager panel for details.",
                ),
                Source::Questions => (
                    "The questions could not be read.",
                    "Check ops/oleg-questions.md in the project's folder.",
                ),
                Source::Folder => (
                    "The project's folder could not be read.",
                    "Check that the vault is available.",
                ),
            },
        ),
    };
    Some(empty(title, detail, cx).debug_selector(move || format!("{card}: {state}")))
}

/// A designed empty state: what is missing, then where it comes from.
fn empty<H: Host>(title: &'static str, detail: &'static str, cx: &mut Context<H>) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    v_flex()
        .gap_1()
        .py(px(5.))
        .child(div().text_sm().child(title))
        .child(
            div()
                .text_size(px(12.))
                .text_color(palette.text_muted)
                .child(detail),
        )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tone {
    Neutral,
    Warning,
    Success,
    Danger,
}

/// A small rounded label: a tag, a PR or a build.
pub(super) fn pill<H: Host>(
    label: impl Into<SharedString>,
    tone: Tone,
    cx: &mut Context<H>,
) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    let color = match tone {
        Tone::Neutral => palette.text_muted,
        Tone::Warning => palette.warning,
        Tone::Success => palette.success,
        Tone::Danger => palette.danger,
    };
    div()
        .flex_none()
        .px(px(7.))
        .rounded(px(4.))
        .text_size(px(12.))
        .line_height(px(18.))
        .text_color(color)
        .bg(color.opacity(0.12))
        .child(label.into())
}

fn builds_row<H: Host>(host: &H, blocks: &Blocks, cx: &mut Context<H>) -> impl IntoElement {
    let palette = okilum_shell_kit::brand::palette(cx);
    let chip = || {
        h_flex()
            .flex_none()
            .gap_1()
            .px(px(10.))
            .py(px(3.))
            .rounded(px(6.))
            .border_1()
            .border_color(palette.border_subtle)
            .text_size(px(13.))
    };
    h_flex()
        .gap_2()
        .flex_wrap()
        .children(blocks.builds.iter().map(|build| {
            let (platform, number) = build.split_once(' ').unwrap_or((build.as_str(), ""));
            chip()
                .child(platform.to_owned())
                .child(div().font_semibold().child(number.to_owned()))
                .child("beta")
        }))
        .when_some(blocks.daily.as_ref(), |row, daily| {
            let path = daily.path.clone();
            let label = chrono::NaiveDate::parse_from_str(&daily.title, "%Y-%m-%d")
                .map(|date| format!("daily {} ↗", date.format("%d.%m")))
                .unwrap_or_else(|_| "daily ↗".into());
            let daily_row = chip()
                .id("t3-project-daily")
                .text_color(palette.text_muted)
                .cursor_pointer()
                .hover(|chip| chip.text_color(palette.text))
                .child(label)
                .on_click(cx.listener(move |this: &mut H, _, window, cx| {
                    this.open_dashboard_note(&path, window, cx);
                }));
            row.child(host.dashboard_note_preview(daily_row, &daily.path, daily.title.clone()))
        })
}

fn review_row<H: Host>(
    host: &H,
    index: usize,
    title: &str,
    path: &str,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let path = path.to_owned();
    let preview_path = path.clone();
    let row = item_row(
        Some(pill("try", Tone::Success, cx)),
        title.to_owned(),
        Some("ready to review".into()),
        cx,
    )
    .id(("t3-review-row", index))
    .child(
        Button::new(SharedString::from(format!("t3-review-open-{index}")))
            .small()
            .outline()
            .label("Open")
            .on_click(cx.listener(move |this: &mut H, _, window, cx| {
                this.open_dashboard_note(&path, window, cx);
            })),
    );
    host.dashboard_note_preview(row, &preview_path, title.into())
}

/// tag · title over a muted meta line · trailing action.
pub(super) fn item_row<H: Host>(
    tag: Option<gpui::Div>,
    title: String,
    meta: Option<String>,
    cx: &mut Context<H>,
) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    h_flex()
        .w_full()
        .min_w_0()
        .items_start()
        .gap_2()
        .py(px(5.))
        .children(tag.map(|tag| div().pt(px(1.)).child(tag)))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                // Two lines at most: a long question reads in full when answered.
                .child(div().min_w_0().line_clamp(2).child(title))
                .when_some(meta.filter(|meta| !meta.is_empty()), |row, meta| {
                    row.child(
                        div()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child(meta),
                    )
                }),
        )
}

fn t3_dashboard_note_row<H: Host>(
    host: &H,
    id: String,
    title: &str,
    path: &str,
    date: Option<String>,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let path = path.to_owned();
    let palette = okilum_shell_kit::brand::palette(cx);
    let preview_path = path.clone();
    let row = h_flex()
        .id(SharedString::from(id))
        .w_full()
        .gap_2()
        .py(px(5.))
        .cursor_pointer()
        .hover(|row| row.text_color(palette.link))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_ellipsis()
                .child(title.to_owned()),
        )
        .children(date.map(|date| {
            div()
                .flex_none()
                .text_size(px(12.))
                .text_color(palette.text_muted)
                .child(date)
        }))
        .on_click(cx.listener(move |this: &mut H, _, window, cx| {
            this.open_dashboard_note(&path, window, cx);
        }));
    host.dashboard_note_preview(row, &preview_path, title.into())
}

fn t3_dashboard_files<H: Host>(
    host: &H,
    id: &'static str,
    label: impl Into<SharedString>,
    folder: &Path,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let folder = folder
        .strip_prefix(host.vault_root())
        .ok()
        .map(okilum_core::vault::note_path);
    let palette = okilum_shell_kit::brand::palette(cx);
    div()
        .id(id)
        .pt_1()
        .text_size(px(12.))
        .text_color(palette.text_muted)
        .cursor_pointer()
        .hover(|link| link.text_color(palette.link))
        .child(label.into())
        .on_click(cx.listener(move |this: &mut H, _, window, cx| {
            this.open_project_files(
                folder.as_deref().filter(|folder| !folder.is_empty()),
                window,
                cx,
            );
        }))
}

/// A header link: a small outlined pill.
fn link_pill<H: Host>(
    id: &'static str,
    label: impl Into<SharedString>,
    cx: &mut Context<H>,
) -> gpui::Stateful<gpui::Div> {
    let palette = okilum_shell_kit::brand::palette(cx);
    div()
        .id(id)
        .flex_none()
        .px(px(9.))
        .rounded_full()
        .border_1()
        .border_color(palette.border_subtle)
        .text_size(px(12.))
        .line_height(px(20.))
        .text_color(palette.text_muted)
        .cursor_pointer()
        .hover(|pill| pill.text_color(palette.text))
        .child(label.into())
}

fn t3_project_header<H: Host>(host: &H, entry: &T3Entry, cx: &mut Context<H>) -> impl IntoElement {
    let directory = &host.navigation().t3;
    let repo = directory
        .project_for(entry)
        .and_then(|project| project.repository_identity.as_ref());
    let folder = entry
        .vault_folder
        .as_deref()
        .filter(|path| path.starts_with(host.vault_root()));
    let relative = folder.map(|folder| {
        let path = folder
            .strip_prefix(host.vault_root())
            .map(okilum_core::vault::note_path)
            .unwrap_or_default();
        (
            if path.is_empty() {
                "vault".to_owned()
            } else {
                path.clone()
            },
            path,
        )
    });
    let repo_link = repo
        .and_then(|repo| repo.web_url.as_deref())
        .filter(|url| okilum_t3::is_http_link(url))
        .map(|url| {
            (
                repo.and_then(|repo| repo.display_name.clone())
                    .unwrap_or_else(|| "Repository".into()),
                url.to_owned(),
            )
        });
    h_flex()
        .gap_3()
        .flex_wrap()
        .child(okilum_shell_kit::projects_picker::t3_icon(
            &entry.project,
            40.,
            cx,
        ))
        .child(
            div()
                .text_2xl()
                .font_bold()
                .child(entry.project.name.clone()),
        )
        .child(div().flex_1())
        .child(
            h_flex()
                .gap_2()
                .flex_wrap()
                .when_some(repo_link, |bar, (label, url)| {
                    bar.child(
                        link_pill("t3-project-repo", format!("{label} ↗"), cx)
                            .on_click(move |_, _, cx| cx.open_url(&url)),
                    )
                })
                .when_some(relative, |bar, (label, path)| {
                    bar.child(
                        link_pill("t3-project-files", label, cx).on_click(cx.listener(
                            move |this: &mut H, _, window, cx| {
                                this.open_project_files(
                                    Some(path.as_str()).filter(|path| !path.is_empty()),
                                    window,
                                    cx,
                                );
                            },
                        )),
                    )
                })
                .when(folder.is_none(), |bar| {
                    let label = entry
                        .linked_vault_issue
                        .map_or("No vault", |issue| issue.label());
                    bar.child(pill(label, Tone::Neutral, cx))
                })
                .when(
                    !portfolio::is_folder_entry(&entry.id)
                        || entry.project.appearance.executor_project.is_some(),
                    |bar| {
                        bar.child(link_pill("t3-project-open", "Open in T3 ↗", cx).on_click(
                            cx.listener(|this: &mut H, _, _, cx| {
                                open_t3_project_in_desktop(this, cx)
                            }),
                        ))
                    },
                ),
        )
}

/// «Open in T3» for the project: the T3 desktop app at the project's Manager,
/// or its most recent top-level thread, through the `t3code://` handler. The
/// web page is only the fallback when no thread or no desktop handler exists.
pub fn open_t3_project_in_desktop<H: Host>(host: &mut H, cx: &mut Context<H>) {
    let target =
        {
            let directory = &host.navigation().t3;
            let Some(entry) = directory.active_entry() else {
                return;
            };
            if portfolio::is_folder_entry(&entry.id)
                && entry.project.appearance.executor_project.is_none()
            {
                return;
            }
            let threads: Vec<_> = directory.threads_for(entry).collect();
            let thread = directory
                .manager_for(entry)
                .thread_id()
                .map(str::to_owned)
                .or_else(|| {
                    threads
                        .iter()
                        .filter(|thread| thread.parent().is_none())
                        .max_by_key(|thread| thread.updated_at.as_deref().and_then(parse_date))
                        .map(|thread| thread.id.clone())
                });
            let identity = entry.peer.as_ref().or(directory.identity.as_ref()).cloned();
            let web = identity.as_ref().zip(directory.origin.as_deref()).and_then(
                |(identity, origin)| {
                    let mut url = url::Url::parse(origin).ok()?;
                    url.path_segments_mut()
                        .ok()?
                        .push("projects")
                        .push(&format!(
                            "{}:{}",
                            identity.environment_id,
                            linked::raw_project_id(entry)
                        ));
                    Some(url.to_string())
                },
            );
            (identity, thread, directory.origin.clone(), web)
        };
    // Without a desktop handler a thread link would go nowhere; the project's
    // web page is the better fallback then.
    let desktop = crate::project::desktop::handler_available(cx);
    match target {
        (Some(identity), Some(thread), origin, web) if desktop || web.is_none() => {
            let _ = web;
            if let Err(error) =
                crate::project::desktop::open_thread_at(&identity, &thread, origin.as_deref(), cx)
            {
                host.set_link_notice(format!("{error:#}"));
                cx.notify();
            }
        }
        (_, _, _, Some(web)) => cx.open_url(&web),
        _ => {}
    }
}

#[derive(Clone, Copy)]
pub(super) enum RowKind {
    Running {
        child: bool,
        /// The Manager row: how many of its children are still open.
        children: Option<usize>,
    },
    Waiting,
    /// An unsettled failed thread, listed under Waiting for you.
    Failed,
    /// An unsettled thread with no live run: idle, completed, interrupted.
    Open,
    Done,
}

pub(super) fn t3_thread_row<H: Host>(
    thread: &Thread,
    kind: RowKind,
    now: chrono::DateTime<chrono::Local>,
    cx: &mut Context<H>,
) -> gpui::Div {
    thread_row::<H>(thread, kind, now, None, cx)
}

fn thread_row<H: Host>(
    thread: &Thread,
    kind: RowKind,
    now: chrono::DateTime<chrono::Local>,
    project: Option<String>,
    cx: &mut Context<H>,
) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    let id = thread.id.clone();
    let status = thread.effective_status();
    let done = matches!(kind, RowKind::Done);
    let label = match kind {
        RowKind::Done => None,
        _ => Some(match status {
            "queued" => "queued",
            "preparing" => "preparing",
            "starting" => "starting",
            "waiting" => "waiting",
            _ if matches!(kind, RowKind::Failed) => "failed",
            _ if matches!(kind, RowKind::Open) => status,
            _ => "running",
        }),
    };
    let age = if done {
        None
    } else {
        thread
            .activity_run_started_at
            .as_deref()
            .or(thread.latest_run_started_at.as_deref())
            .or(thread.created_at.as_deref())
            .or(thread.updated_at.as_deref())
            .and_then(parse_date)
            .map(|date| relative_age(now.signed_duration_since(date).num_minutes()))
    };
    let model = thread
        .model_selection
        .as_ref()
        .map(|model| model.model.as_str())
        .or(thread.model.as_deref())
        .filter(|model| !model.trim().is_empty());
    let children = match kind {
        RowKind::Running {
            children: Some(count),
            ..
        } if count > 0 => Some(format!(
            "{count} {}",
            if count == 1 { "child" } else { "children" }
        )),
        _ => None,
    };
    let meta = match (label, &children) {
        (Some("waiting"), Some(children)) => {
            vec![format!("waiting for {children}")]
        }
        // Done rows are one line in the mockup: «title — merged» + PR pill.
        _ if done => Vec::new(),
        _ => label
            .map(str::to_owned)
            .into_iter()
            .chain(model.map(str::to_owned))
            .chain(age)
            .collect(),
    }
    .join(" · ");
    let mut seen = BTreeSet::new();
    let prs: Vec<_> = thread
        .pull_requests
        .iter()
        .flatten()
        .chain(thread.linked_pull_request.iter())
        .filter(|pr| seen.insert(&pr.url) && pr.source.as_deref() != Some("stack-dismissed"))
        .filter(|pr| !done || pr.state() == Some("merged"))
        .filter(|pr| okilum_t3::is_http_link(&pr.url))
        .collect();
    let merged = done && !prs.is_empty();
    let title = if merged {
        format!("{} — merged", thread.title)
    } else {
        thread.title.clone()
    };
    let manager_row = matches!(
        kind,
        RowKind::Running {
            children: Some(_),
            ..
        }
    );
    let dot_color = match kind {
        RowKind::Done | RowKind::Open => None,
        RowKind::Waiting => Some(palette.warning),
        RowKind::Failed => Some(palette.danger),
        _ if status == "waiting" => Some(palette.warning),
        _ => Some(palette.success),
    };
    let pills = if manager_row && prs.len() > 2 {
        vec![pill(format!("{} PR", prs.len()), Tone::Neutral, cx).into_any_element()]
    } else {
        prs.iter()
            .map(|pr| {
                let (text, tone) = if pr.failing() {
                    (format!("PR {} · checks failed", pr.number), Tone::Danger)
                } else {
                    match pr.state() {
                        Some("merged") => (format!("PR {}", pr.number), Tone::Success),
                        Some("closed") => (format!("PR {} · closed", pr.number), Tone::Neutral),
                        _ => (format!("PR {}", pr.number), Tone::Neutral),
                    }
                };
                let url = pr.url.clone();
                pill(text, tone, cx)
                    .id(SharedString::from(format!("t3-pr-{}-{url}", thread.id)))
                    .cursor_pointer()
                    .on_click(move |_, _, cx| cx.open_url(&url))
                    .into_any_element()
            })
            .collect()
    };
    // One pill sits beside the title, as in the mockup. More pills wrap on
    // their own line under the text: beside it they would take the row's
    // width and squeeze the title and «running · model · age» into a
    // one-letter column (#3993, six PR pills on idunn).
    let inline_pills = pills.len() <= 1;
    let text_indent = if dot_color.is_some() { 15. } else { 0. };
    let main = h_flex()
        .id(SharedString::from(format!("t3-dashboard-thread-{id}")))
        .flex_1()
        .min_w_0()
        .items_start()
        .gap_2()
        .py(px(5.))
        .cursor_pointer()
        .hover(|row| row.text_color(palette.link))
        .children(dot_color.map(|color| div().pt(px(7.)).child(dot(color))))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .debug_selector(|| "t3-thread-row-title".into())
                        .min_w_0()
                        .line_clamp(2)
                        .child(title),
                )
                .when(!meta.is_empty(), |row| {
                    row.child(
                        div()
                            .debug_selector(|| "t3-thread-row-meta".into())
                            .min_w_0()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child(meta),
                    )
                }),
        )
        .on_click(cx.listener(move |this: &mut H, _, window, cx| {
            if let Some(project) = project.as_deref() {
                super::enter_t3_project_thread(this, project, &id, window, cx);
            } else {
                open_dashboard_thread(this, &id, cx);
            }
        }));
    let (beside, below) = if inline_pills {
        (pills, Vec::new())
    } else {
        (Vec::new(), pills)
    };
    v_flex()
        .w_full()
        .min_w_0()
        .when(
            matches!(kind, RowKind::Running { child: true, .. }),
            |row| row.pl_4(),
        )
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_start()
                .gap_2()
                .child(main)
                .when(!beside.is_empty(), |row| {
                    row.child(h_flex().flex_none().pt(px(6.)).gap_1().children(beside))
                }),
        )
        .when(!below.is_empty(), |row| {
            row.child(
                h_flex()
                    .debug_selector(|| "t3-thread-row-pills".into())
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .gap_1()
                    .pl(px(text_indent))
                    .pb(px(5.))
                    .children(below),
            )
        })
}

/// Opens a control-plane topic (an `okilum://control-plane` link, #3578) in
/// the Пульт of its project: the active Пульт when its fold has the topic,
/// otherwise the T3 project whose vault folder is named like the topic's
/// project key, otherwise the vault-root (Grove) project. Before the T3
/// project list has loaded the topic waits and opens once it arrives.
pub fn open_t3_dashboard_topic<H: Host>(
    host: &mut H,
    topic: String,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    if !reader_features::enabled(reader_features::Feature::Agents, cx) {
        host.set_link_notice(
            "Topic links open in the Dashboard; turn on Agents in Settings.".into(),
        );
        cx.notify();
        return;
    }
    let root = host.vault_root().to_path_buf();
    let directory = &host.navigation().t3;
    let here = directory.active_id.clone().filter(|_| {
        directory
            .dashboard
            .vault_blocks
            .control_plane
            .as_ref()
            .is_some_and(|fold| view::topic(fold, &topic).is_some())
    });
    if here.is_none() && directory.entries.is_empty() {
        host.navigation_mut().t3.pending_topic = Some(topic);
        super::ensure_t3_picker(host, cx);
        return;
    }
    let key = view::topic_project(&topic);
    let local = |entry: &&T3Entry| entry.peer.is_none();
    let target = here.or_else(|| {
        let entries = &host.navigation().t3.entries;
        entries
            .iter()
            .filter(local)
            .find(|entry| {
                entry
                    .vault_folder
                    .as_deref()
                    .and_then(Path::file_name)
                    .is_some_and(|name| name == key)
            })
            .or_else(|| {
                entries
                    .iter()
                    .filter(local)
                    .find(|entry| entry.vault_folder.as_deref() == Some(root.as_path()))
            })
            .map(|entry| entry.id.clone())
    });
    let Some(target) = target else {
        host.set_link_notice(format!("No T3 project here has the topic {topic}."));
        cx.notify();
        return;
    };
    let showing = viewing_t3_dashboard(host)
        && host.navigation().t3.active_id.as_deref() == Some(target.as_str());
    if !showing {
        super::enter_t3_project(host, &target, window, cx);
    }
    let dashboard = &mut host.navigation_mut().t3.dashboard;
    dashboard.chat = None;
    dashboard.topic = Some(topic);
    cx.notify();
}

/// A topic link that arrived before the T3 project list: open it now.
pub(super) fn open_pending_topic<H: Host>(host: &mut H, cx: &mut Context<H>) {
    let directory = &mut host.navigation_mut().t3;
    if directory.entries.is_empty() {
        if let Some(error) = directory.error.clone() {
            if directory.pending_topic.take().is_some() {
                host.set_link_notice(format!("The topic link needs T3 projects: {error}"));
            }
        }
        return;
    }
    let Some(topic) = directory.pending_topic.take() else {
        return;
    };
    let this = cx.entity();
    let window = host.window_handle();
    cx.defer(move |cx| {
        let _ = window.update(cx, |_, window, cx| {
            this.update(cx, |host, cx| {
                open_t3_dashboard_topic(host, topic, window, cx)
            });
        });
    });
}

pub(super) fn open_dashboard_thread<H: Host>(host: &mut H, id: &str, cx: &mut Context<H>) {
    let thread = {
        let directory = &host.navigation().t3;
        directory
            .active_entry()
            .and_then(|entry| directory.threads_for(entry).find(|thread| thread.id == id))
            .cloned()
    };
    let Some(thread) = thread else {
        return;
    };
    let weak = cx.entity().downgrade();
    let chat = {
        let directory = &host.navigation().t3;
        cx.new(|cx| new_chat(thread, directory, false, weak, cx))
    };
    host.navigation_mut().t3.dashboard.chat = Some(chat);
    cx.notify();
}

fn dot(color: Hsla) -> gpui::Div {
    div().flex_shrink_0().size(px(7.)).rounded_full().bg(color)
}

fn parse_date(value: &str) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    chrono::DateTime::parse_from_rfc3339(value).ok()
}

fn relative_age(minutes: i64) -> String {
    match minutes {
        ..=0 => "Just now".into(),
        1..=59 => format!("{minutes} min ago"),
        60..=1439 => format!("{} h ago", minutes / 60),
        _ => format!("{} d ago", minutes / 1440),
    }
}

/// Every unsettled thread lands in exactly one block, with the same
/// predicates as the picker's activity (`okilum_t3::projects::catalog`).
struct Buckets<'a> {
    waiting: Vec<&'a Thread>,
    failed: Vec<&'a Thread>,
    running: Vec<(&'a Thread, bool)>,
    /// Idle, completed or interrupted threads not yet settled, newest first.
    open: Vec<&'a Thread>,
}

fn buckets<'a>(
    threads: &[&'a Thread],
    manager: Option<&str>,
    manager_answers_here: bool,
) -> Buckets<'a> {
    let mut waiting = Vec::new();
    let mut failed = Vec::new();
    let mut active = Vec::new();
    let mut open = Vec::new();
    for &thread in threads.iter().filter(|thread| !thread.is_settled()) {
        let answered_in_manager = manager_answers_here && Some(thread.id.as_str()) == manager;
        if replies::waiting(thread) && !answered_in_manager {
            waiting.push(thread);
        } else if thread.is_failed() {
            failed.push(thread);
        } else if thread.is_active() {
            active.push(thread);
        } else {
            open.push(thread);
        }
    }
    let newest_first = |thread: &&Thread| {
        (
            std::cmp::Reverse(thread.updated_at.as_deref().and_then(parse_date)),
            thread.id.clone(),
        )
    };
    failed.sort_by_key(newest_first);
    open.sort_by_key(newest_first);
    Buckets {
        waiting,
        failed,
        running: running_threads(&active, manager),
        open,
    }
}

/// An unsettled failed thread: «failed — decide» with an Open action.
fn failed_row<H: Host>(
    thread: &Thread,
    now: chrono::DateTime<chrono::Local>,
    cx: &mut Context<H>,
) -> gpui::Div {
    let id = thread.id.clone();
    h_flex()
        .items_start()
        .gap_2()
        .child(
            div()
                .pt(px(6.))
                .child(pill("failed — decide", Tone::Danger, cx)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(t3_thread_row::<H>(thread, RowKind::Failed, now, cx)),
        )
        .child(
            Button::new(SharedString::from(format!("t3-failed-open-{id}")))
                .outline()
                .small()
                .label("Open")
                .on_click(
                    cx.listener(move |host: &mut H, _, _, cx| open_dashboard_thread(host, &id, cx)),
                ),
        )
}

fn running_threads<'a>(threads: &[&'a Thread], manager: Option<&str>) -> Vec<(&'a Thread, bool)> {
    let mut rows: Vec<_> = threads
        .iter()
        .copied()
        .filter(|thread| thread.is_active())
        .collect();
    rows.sort_by_key(|thread| {
        (
            thread.id.as_str() != manager.unwrap_or_default(),
            std::cmp::Reverse(thread.updated_at.as_deref().and_then(parse_date)),
            thread.id.as_str(),
        )
    });
    let mut result = Vec::with_capacity(rows.len());
    let mut seen = BTreeSet::new();
    if let Some(manager) = manager {
        if let Some(thread) = rows.iter().find(|thread| thread.id == manager) {
            seen.insert(thread.id.as_str());
            result.push((*thread, false));
        }
        for thread in rows
            .iter()
            .filter(|thread| thread.parent() == Some(manager))
        {
            if seen.insert(thread.id.as_str()) {
                result.push((*thread, true));
            }
        }
    }
    for thread in rows {
        if seen.insert(thread.id.as_str()) {
            result.push((thread, false));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::super::manager::find_named_manager;
    use super::{buckets, catalog, done_sessions, ManagerMatch, PathBuf, Project, T3Entry, Thread};

    fn entry(name: &str) -> T3Entry {
        T3Entry {
            id: "p1".into(),
            peer: None,
            group: catalog::Group::Brain,
            vault_folder: None,
            vault_root: None,
            vault_name: None,
            linked_vault_issue: None,
            workspace_root: None,
            local_workspace: None,
            sort_name: None,
            cadence: None,
            archived: false,
            repository: None,
            activity: Default::default(),
            threads: Vec::new(),
            project: Project {
                folder: PathBuf::new(),
                name: name.into(),
                kind: okilum_t3::projects::Kind::Knowledge,
                environment: None,
                manager_project: None,
                manager: okilum_t3::projects::Manager::NotStarted,
                appearance: Default::default(),
            },
        }
    }

    fn thread(id: &str, title: &str, settled: bool) -> Thread {
        Thread {
            id: id.into(),
            project_id: "p1".into(),
            title: title.into(),
            settled,
            ..Default::default()
        }
    }

    #[test]
    fn find_named_manager_matches_full_leaf_and_bare_manager_uniquely() {
        let health = entry("Brain · Health");
        let leaf_owner = thread("t1", "Health — Олег", false);
        assert_eq!(
            find_named_manager(&health, &[&leaf_owner]),
            ManagerMatch::Found(&leaf_owner)
        );

        let full_manager = thread("t2", "Brain · Health manager", false);
        assert_eq!(
            find_named_manager(&health, &[&leaf_owner, &full_manager]),
            ManagerMatch::Found(&full_manager)
        );

        let bare = thread("t3", "Manager", false);
        assert_eq!(
            find_named_manager(&health, &[&bare]),
            ManagerMatch::Found(&bare)
        );

        let settled = thread("t4", "Health — Олег", true);
        assert_eq!(find_named_manager(&health, &[&settled]), ManagerMatch::None);

        let dup = thread("t5", "Health manager", false);
        assert_eq!(
            find_named_manager(&health, &[&leaf_owner, &dup]),
            ManagerMatch::Ambiguous
        );
    }

    fn with_status(id: &str, status: &str, updated: &str) -> Thread {
        Thread {
            status: status.into(),
            updated_at: Some(updated.into()),
            ..thread(id, id, false)
        }
    }

    /// #3993: settled one-off sessions start collapsed behind one toggle, so a
    /// day of `/root/…_measure` sessions does not crowd out topic results.
    #[test]
    fn done_today_sessions_start_collapsed_behind_one_toggle() {
        assert_eq!(done_sessions(0, false), (0, None));
        assert_eq!(done_sessions(0, true), (0, None));
        assert_eq!(
            done_sessions(63, false),
            (0, Some("63 sessions finished today ▸".to_owned()))
        );
        assert_eq!(
            done_sessions(1, false),
            (0, Some("1 session finished today ▸".to_owned()))
        );
        assert_eq!(
            done_sessions(63, true),
            (63, Some("Hide 63 sessions ▾".to_owned()))
        );
    }

    #[test]
    fn failed_and_idle_open_threads_reach_the_dashboard() {
        // A work project on 02.12: 2 failed + idle/completed/interrupted.
        let threads = [
            with_status("f1", "failed", "2026-12-01T10:00:00Z"),
            with_status("f2", "failed", "2026-12-02T10:00:00Z"),
            with_status("manager", "idle", "2026-12-02T09:00:00Z"),
            with_status("main", "completed", "2026-12-02T11:00:00Z"),
            with_status("review", "interrupted", "2026-11-30T08:00:00Z"),
            Thread {
                settled: true,
                ..with_status("gone", "completed", "2026-12-02T12:00:00Z")
            },
        ];
        let refs: Vec<_> = threads.iter().collect();
        let blocks = buckets(&refs, Some("manager"), true);
        let ids = |rows: &[&Thread]| rows.iter().map(|t| t.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&blocks.failed), ["f2", "f1"]);
        assert_eq!(ids(&blocks.open), ["main", "manager", "review"]);
        assert!(blocks.waiting.is_empty() && blocks.running.is_empty());

        let projection = catalog::Catalog {
            threads: threads.iter().map(|t| (t.id.clone(), t.clone())).collect(),
            ..Default::default()
        };
        let activity = projection.activity()["p1"].clone();
        assert_eq!(
            activity.headline(),
            Some((catalog::State::Failed, blocks.failed.len())),
            "picker «failed · N» matches the dashboard's failed rows"
        );
    }

    #[test]
    fn subagent_wait_is_running_and_user_input_is_waiting() {
        let manager = Thread {
            pending_background_tasks: vec![okilum_t3::stream::shell::BackgroundTask {
                kind: Some("subagent".into()),
                awaited: Some(true),
            }],
            ..with_status("manager", "running", "2026-12-02T10:00:00Z")
        };
        let child = Thread {
            parent_thread_id: Some("manager".into()),
            ..with_status("child", "running", "2026-12-02T10:00:00Z")
        };
        let asking = Thread {
            has_pending_user_input: true,
            ..with_status("asking", "waiting", "2026-12-02T10:00:00Z")
        };
        let refs = [&manager, &child, &asking];
        let blocks = buckets(&refs, Some("manager"), false);
        assert_eq!(
            blocks
                .waiting
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>(),
            ["asking"]
        );
        assert_eq!(blocks.running.len(), 2);
    }

    #[test]
    fn rules_reread_tracks_saved_layers_and_formats_fixed_message() {
        use okilum_core::agent_rules::{Layer, Provenance};

        let root = PathBuf::from("/vault");
        let layer = |path: &str| Layer {
            path: PathBuf::from(path),
            provenance: Provenance::Ancestor,
            source: Some(String::new()),
            error: None,
            duplicate_lines: Vec::new(),
            similar_lines: Vec::new(),
            shims: Vec::new(),
        };
        let contract = layer("@AgentContract.md");
        let root_agents = layer("AGENTS.md");
        let demo_agents = layer("state/demo/AGENTS.md");
        let layers = [&contract, &root_agents, &demo_agents];

        let mut reread = super::RulesReread::default();
        assert!(reread.note_saved(&root, &root.join("state/demo/AGENTS.md")));
        assert!(reread.note_saved(&root, &root.join("notes/unrelated.md")));
        assert_eq!(
            reread.matching_layers(&root, &layers),
            vec!["state/demo/AGENTS.md".to_owned()]
        );
        assert_eq!(
            super::rules_reread_message(&["state/demo/AGENTS.md".to_owned()]),
            "Rules changed: state/demo/AGENTS.md. Re-read them before your next step."
        );

        assert!(reread.note_saved(&root, &root.join("AGENTS.md")));
        let matched = reread.matching_layers(&root, &layers);
        assert_eq!(matched, vec!["AGENTS.md", "state/demo/AGENTS.md"]);
        assert_eq!(
            super::rules_reread_message(&matched),
            "Rules changed: AGENTS.md, state/demo/AGENTS.md. Re-read them before your next step."
        );

        reread.mark_sent(&matched);
        assert!(reread.matching_layers(&root, &layers).is_empty());

        // Switching vaults clears unsent saves from the previous vault.
        assert!(reread.note_saved(&root, &root.join("AGENTS.md")));
        assert!(reread
            .matching_layers(std::path::Path::new("/other-vault"), &layers)
            .is_empty());
    }

    #[test]
    fn manager_fallback_matches_pane_wording_for_unusable_manager_states() {
        let demo = entry("Demo");
        let mut directory = super::Directory::default();
        directory.error = Some("T3 returned HTTP 503".into());
        let fallback = super::manager_fallback_info(&directory, Some(&demo));
        assert_eq!(fallback.title, "T3 connection failed");
        assert!(fallback.detail.starts_with("T3 returned HTTP 503"));

        for error in ["T3 returned HTTP 401", "not connected to T3"] {
            directory.error = Some(error.into());
            let fallback = super::manager_fallback_info(&directory, Some(&demo));
            assert_eq!(fallback.title, "T3 authentication required");
            assert!(fallback.detail.contains("sign-in and pairing"));
        }

        directory.error = None;
        assert_eq!(
            super::manager_fallback_info(&directory, Some(&demo)).detail,
            "Pair Okilum with T3 to load the manager thread."
        );
    }

    #[test]
    fn checkout_rule_label_formats_shims_and_local_checkout_root_excludes_linked_and_vault() {
        use okilum_core::agent_rules::{Layer, Provenance};
        let layer = Layer {
            path: PathBuf::from("AGENTS.md"),
            provenance: Provenance::Ancestor,
            source: Some("# rules".into()),
            error: None,
            duplicate_lines: Vec::new(),
            similar_lines: Vec::new(),
            shims: vec![PathBuf::from("CLAUDE.md")],
        };
        assert_eq!(super::checkout_rule_label(&layer), "CLAUDE.md → AGENTS.md");

        let vault = PathBuf::from("/home/user/vault");
        let mut local = entry("Repo");
        local.workspace_root = Some("/home/user/src/repo".into());
        assert_eq!(
            super::local_checkout_root(&vault, &local),
            Some(PathBuf::from("/home/user/src/repo"))
        );

        let mut inside = entry("VaultProject");
        inside.workspace_root = Some("/home/user/vault/state/repo".into());
        assert_eq!(super::local_checkout_root(&vault, &inside), None);

        let mut linked = local.clone();
        linked.peer = Some(okilum_t3::ServerIdentity {
            environment_id: "peer-1".into(),
            label: "M4".into(),
        });
        assert_eq!(super::local_checkout_root(&vault, &linked), None);
    }
}

#[cfg(test)]
mod row_layout_tests {
    use super::test_host::TestHost;
    use super::*;
    use ::core::prelude::v1::test;
    use okilum_t3::stream::shell::PullRequest;

    /// #3993 on idunn: six PR pills beside a Running now row squeezed
    /// «running · model · age» into a one-letter column.
    #[gpui::test]
    async fn many_pull_requests_leave_the_text_full_width(cx: &mut gpui::TestAppContext) {
        cx.update(crate::test_init);
        let root = tempfile::tempdir().unwrap();
        let root = root.path().to_path_buf();
        let now = chrono::Local::now();
        let started = (now - chrono::Duration::minutes(29)).to_rfc3339();
        let thread = Thread {
            id: "t-running".into(),
            project_id: "p".into(),
            title: "Linux beta merge queue".into(),
            status: "running".into(),
            model: Some("synthetic-model".into()),
            activity_run_started_at: Some(started),
            pull_requests: Some(
                [1180, 1190, 1186, 1188, 1210, 1211]
                    .into_iter()
                    .map(|number| PullRequest {
                        url: format!("https://forge.example.org/demo/player/pulls/{number}"),
                        number,
                        source: None,
                        state: Some("open".into()),
                        snapshot: None,
                        watch: None,
                    })
                    .collect(),
            ),
            ..Default::default()
        };
        const WIDTH: f32 = 420.;
        let (_view, cx) = cx.add_window_view(|window, _| {
            let mut host = TestHost::new(root.clone(), window.window_handle());
            host.content = Some(Box::new(move |_, cx| {
                div()
                    .w(px(WIDTH))
                    .child(thread_row::<TestHost>(
                        &thread,
                        RowKind::Running {
                            child: false,
                            children: None,
                        },
                        now,
                        None,
                        cx,
                    ))
                    .into_any_element()
            }));
            host
        });
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        let meta = cx.debug_bounds("t3-thread-row-meta").expect("meta line");
        let title = cx.debug_bounds("t3-thread-row-title").expect("title");
        let pills = cx.debug_bounds("t3-thread-row-pills").expect("pill row");
        for (name, bounds) in [("title", title), ("meta", meta)] {
            assert!(
                bounds.size.width > px(WIDTH * 0.8),
                "{name} keeps the row width: {bounds:?}"
            );
            assert!(
                bounds.size.height < px(40.),
                "{name} is not wrapped letter by letter: {bounds:?}"
            );
        }
        assert!(
            pills.top() >= meta.bottom(),
            "the pills wrap below the text: {pills:?} vs {meta:?}"
        );
        assert!(
            pills.right() <= px(WIDTH),
            "the pills stay inside the row: {pills:?}"
        );
    }
}
