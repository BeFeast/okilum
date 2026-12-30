//! The project template inside the Пульт (#3993): two persistent entries
//! (`Manager`, `Bugs & Ideas`), direction owners, deterministic Enter
//! routing and the explicit «Исследовать» / «В работу» actions. All
//! decisions are made by `okilum_core::project_template`; this module only
//! loads, renders and calls T3 with the ids that module fixed.
use super::*;
use gpui::EventEmitter;
use gpui_component::input::{InputEvent, Textarea, TextareaState};
use okilum_core::feedback_intake::{self as intake, ProjectFeedback};
use okilum_core::project_template::{
    self as tpl, Binding, EnterRoute, Phase, Role, RowState, Sections, View,
};

#[derive(Clone, Debug)]
pub(super) struct Snapshot {
    template: tpl::Template,
    resolved: Vec<tpl::Resolved>,
    entries: Vec<tpl::BugIdea>,
    research: Vec<tpl::Research>,
    queue: Vec<tpl::QueueEntry>,
    queue_error: Option<String>,
    /// Launch's Forgejo feedback intake for this project (#3996), read only.
    feedback: Option<ProjectFeedback>,
    feedback_error: Option<String>,
}

#[derive(Default)]
pub(in crate::reader_project_navigation::t3_picker) struct State {
    /// `(entry id, folder)` the snapshot belongs to.
    key: Option<(String, PathBuf)>,
    snapshot: Option<Result<Option<Snapshot>, String>>,
    load: Option<Task<()>>,
    view: View,
    research_open: bool,
    execution_open: bool,
    composer: Option<(Entity<Composer>, Subscription)>,
    busy: bool,
    notice: Option<String>,
    /// The text and operation id of a Bugs & Ideas entry not yet discussed:
    /// a retry of the same text reuses the id.
    pending_entry: Option<(String, String)>,
}

impl State {
    fn snapshot(&self) -> Option<&Snapshot> {
        self.snapshot.as_ref()?.as_ref().ok()?.as_ref()
    }
}

/// The active project uses the template.
pub(super) fn active<H: Host>(host: &H) -> bool {
    let directory = &host.navigation().t3;
    directory.active_entry().is_some_and(|entry| {
        directory
            .dashboard
            .template
            .key
            .as_ref()
            .is_some_and(|(id, _)| *id == entry.id)
            && directory.dashboard.template.snapshot().is_some()
    })
}

/// The project folder of an entry that may use the template: a vault folder
/// other than the vault root itself (the Grove Пульт is a portfolio).
fn folder_of(entry: &T3Entry, vault_root: &Path) -> Option<PathBuf> {
    entry
        .vault_folder
        .clone()
        .filter(|folder| folder != vault_root)
}

pub(super) fn sync<H: Host>(host: &mut H, changed: bool, cx: &mut Context<H>) {
    let root = host.vault_root().to_path_buf();
    let state_dir = host.session_directory().map(Path::to_path_buf);
    let directory = &mut host.navigation_mut().t3;
    let key = directory
        .active_entry()
        .and_then(|entry| Some((entry.id.clone(), folder_of(entry, &root)?)));
    if directory.dashboard.template.key != key {
        // Another project: its pane starts on its Manager again.
        directory.dashboard.role_pane = None;
    }
    let template = &mut directory.dashboard.template;
    if template.key != key {
        let composer = template.composer.take();
        *template = State {
            key: key.clone(),
            composer,
            ..State::default()
        };
    } else if !changed || template.busy {
        return;
    }
    let (Some((_, folder)), Some(state_dir)) = (key.clone(), state_dir) else {
        return;
    };
    template.load = Some(cx.spawn(async move |host, cx| {
        let result = cx
            .background_executor()
            .spawn(async move { load(&root, &folder, &state_dir) })
            .await;
        let _ = host.update(cx, |host, cx| {
            let template = &mut host.navigation_mut().t3.dashboard.template;
            if template.key == key {
                template.snapshot = Some(result);
                ensure_composer(host, cx);
                // The template may bind the Manager (#3993): open it now.
                sync_t3_dashboard_manager(host, cx);
                cx.notify();
            }
        });
    }));
}

fn load(root: &Path, folder: &Path, state: &Path) -> Result<Option<Snapshot>, String> {
    let manifest = okilum_t3::area_files::read(folder, "project")
        .map_err(|error| format!("{error:#}"))?
        .map(|document| document.value);
    let folder_name = folder
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let slug = manifest
        .as_ref()
        .and_then(|manifest| manifest["slug"].as_str())
        .unwrap_or(&folder_name)
        .to_owned();
    let mapping = tpl::mapping_entry(root, &slug).map_err(|error| format!("{error:#}"))?;
    let Some(template) = tpl::Template::resolve(&folder_name, manifest.as_ref(), mapping.as_ref())
        .map_err(|error| format!("{error:#}"))?
    else {
        return Ok(None);
    };
    let text = |error: anyhow::Error| format!("{error:#}");
    let resolved = tpl::resolve_bindings(&template, state).map_err(text)?;
    let entries = tpl::BugsIdeas::open(&template, state)
        .entries()
        .map_err(text)?;
    let research = tpl::ResearchJournal::open(&template, state)
        .records()
        .map_err(text)?;
    let (queue, queue_error) = match tpl::WorkQueue::in_vault(root).entries(&template) {
        Ok(queue) => (queue, None),
        Err(error) => (Vec::new(), Some(text(error))),
    };
    let (feedback, feedback_error) = match intake::read(root, &template.slug) {
        Ok(feedback) => (feedback.filter(|feedback| !feedback.is_empty()), None),
        Err(error) => (None, Some(text(error))),
    };
    Ok(Some(Snapshot {
        template,
        resolved,
        entries,
        research,
        queue,
        queue_error,
        feedback,
        feedback_error,
    }))
}

/// T3 state of a thread for the sections, by its stable id.
fn phase(directory: &Directory, entry: &T3Entry, thread_id: &str) -> Phase {
    let threads = directory
        .peer_snapshot(entry)
        .map_or(&directory.threads, |snapshot| &snapshot.threads);
    let Some(thread) = threads.get(thread_id) else {
        return Phase::Unknown;
    };
    if thread.needs_user() {
        Phase::WaitingForUser
    } else if !thread.is_settled() && thread.is_active() {
        Phase::Running
    } else {
        Phase::Finished {
            result: thread
                .linked_pull_request
                .iter()
                .chain(thread.pull_requests.iter().flatten())
                .map(|pull_request| pull_request.url.clone())
                .next(),
        }
    }
}

pub(super) fn sections(directory: &Directory, entry: &T3Entry, snapshot: &Snapshot) -> Sections {
    tpl::sections(&snapshot.research, &snapshot.queue, |thread| {
        phase(directory, entry, thread)
    })
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

pub(super) fn render<H: Host>(
    host: &H,
    entry: &T3Entry,
    cx: &mut Context<H>,
) -> Option<AnyElement> {
    let directory = &host.navigation().t3;
    let state = &directory.dashboard.template;
    if state.key.as_ref().is_none_or(|(id, _)| *id != entry.id) {
        return None;
    }
    let palette = okilum_shell_kit::brand::palette(cx);
    let snapshot = match state.snapshot.as_ref()? {
        Ok(Some(snapshot)) => snapshot,
        Ok(None) => return None,
        Err(error) => {
            return Some(
                div()
                    .id("pult-template-error")
                    .text_sm()
                    .text_color(palette.text_muted)
                    .child(format!("Шаблон проекта не прочитан · {error}"))
                    .into_any_element(),
            );
        }
    };
    let sections = sections(directory, entry, snapshot);
    let template = &snapshot.template;
    let binding_of = |role: &Role| {
        snapshot
            .resolved
            .iter()
            .find(|resolved| resolved.role == *role)
            .map(|resolved| &resolved.binding)
    };
    let tab = |id: String, label: String, view: View, role: Role, cx: &mut Context<H>| {
        let selected = state.view == view;
        let unresolved = !matches!(binding_of(&role), Some(Binding::Bound { .. }));
        let label = if unresolved {
            format!("{label} · не привязан")
        } else {
            label
        };
        let button = Button::new(SharedString::from(id))
            .small()
            .label(label)
            .on_click(cx.listener(move |host: &mut H, _, _, cx| {
                let state = &mut host.navigation_mut().t3.dashboard.template;
                state.view = view.clone();
                state.notice = None;
                sync_pane(host, cx);
                cx.notify();
            }));
        if selected {
            button.primary()
        } else {
            button.outline()
        }
    };
    let mut entries = h_flex().id("pult-template-entries").gap_2().flex_wrap();
    entries = entries
        .child(tab(
            "pult-entry-manager".into(),
            "Manager".into(),
            View::Overview,
            Role::Manager,
            cx,
        ))
        .child(tab(
            "pult-entry-bugs-ideas".into(),
            "Bugs & Ideas".into(),
            View::BugsIdeas,
            Role::BugsIdeas,
            cx,
        ));
    for direction in &template.directions {
        entries = entries.child(tab(
            format!("pult-entry-direction-{}", direction.id),
            direction.label.clone(),
            View::Direction(direction.id.clone()),
            Role::Direction(direction.id.clone()),
            cx,
        ));
    }
    // Decisions first: unresolved or conflicting bindings, then commissions
    // that wait for the person, failed or finished without a result.
    let mut decisions = v_flex().id("pult-template-decisions").gap_1();
    let mut decision_count = 0;
    for resolved in &snapshot.resolved {
        let text = match &resolved.binding {
            Binding::Bound { .. } => continue,
            Binding::Conflict(why) => format!("Расхождение привязки · {why}"),
            Binding::Pending { .. } => format!(
                "{} · создание не подтверждено, повторите «Создать»",
                template.label(&resolved.role)
            ),
            Binding::Missing if template.create_missing => {
                format!("{} · сессии ещё нет", template.label(&resolved.role))
            }
            Binding::Missing => format!(
                "{} · stable ID не указан в manifest/маппинге; ничего не создаётся",
                template.label(&resolved.role)
            ),
        };
        decision_count += 1;
        decisions = decisions.child(div().text_sm().child(text));
    }
    for row in &sections.decisions {
        decision_count += 1;
        decisions = decisions.child(commission_row::<H>(row, true, cx));
    }
    let can_create = template.create_missing
        && snapshot.resolved.iter().any(|resolved| {
            resolved.role != Role::Manager
                && matches!(resolved.binding, Binding::Missing | Binding::Pending { .. })
        });
    let target = target_label(template, &state.view);
    let composer = state
        .composer
        .as_ref()
        .map(|(composer, _)| composer.clone());
    let bugs_list =
        (state.view == View::BugsIdeas).then(|| bugs_list::<H>(snapshot, state.busy, cx));
    let feedback_list = (state.view == View::BugsIdeas)
        .then(|| feedback_list::<H>(snapshot, cx))
        .flatten();
    Some(
        v_flex()
            .id("pult-project-template")
            .w_full()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(palette.border)
            .child(entries)
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .child(if decision_count == 0 {
                                "Нужно решение · ничего".to_owned()
                            } else {
                                format!("Нужно решение · {decision_count}")
                            }),
                    )
                    .child(decisions)
                    .when(can_create, |view| {
                        view.child(
                            Button::new("pult-template-create")
                                .small()
                                .outline()
                                .disabled(state.busy)
                                .label("Создать недостающие сессии (пустые, без запуска модели)")
                                .on_click(
                                    cx.listener(|host: &mut H, _, _, cx| create_missing(host, cx)),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .id("pult-template-target")
                    .text_sm()
                    .text_color(palette.text_muted)
                    .child(target),
            )
            .children(composer)
            .when_some(state.notice.clone(), |view, notice| {
                view.child(div().id("pult-template-notice").text_sm().child(notice))
            })
            .children(bugs_list)
            .children(feedback_list)
            .when_some(snapshot.queue_error.clone(), |view, error| {
                view.child(
                    div()
                        .text_xs()
                        .text_color(palette.text_muted)
                        .child(format!("Очередь Launch недоступна · {error}")),
                )
            })
            .child(section::<H>(
                "pult-section-research",
                "Исследования",
                &sections.research,
                sections.research_open(),
                state.research_open,
                |state| &mut state.research_open,
                cx,
            ))
            .child(section::<H>(
                "pult-section-execution",
                "Исполнение",
                &sections.execution,
                sections.execution_open(),
                state.execution_open,
                |state| &mut state.execution_open,
                cx,
            ))
            .into_any_element(),
    )
}

/// Where Enter goes in this view, stated before anything is typed.
pub(super) fn target_label(template: &tpl::Template, view: &View) -> String {
    match view {
        View::Overview => "Enter: Manager".to_owned(),
        View::BugsIdeas => {
            "Enter: save to Bugs & Ideas, then discuss · разработка не начинается".to_owned()
        }
        View::Direction(id) => format!(
            "Enter: {} owner",
            template.label(&Role::Direction(id.clone()))
        ),
    }
}

fn row_state_text(state: &RowState) -> String {
    match state {
        RowState::Queued(None) => "в очереди".into(),
        RowState::Queued(Some(reason)) => format!("в очереди · {reason}"),
        RowState::Starting => "запускается".into(),
        RowState::Running => "работает".into(),
        RowState::WaitingForUser => "ждёт ответа".into(),
        RowState::Failed(error) => format!("сбой · {error}"),
        RowState::NoResult { next_step: None } => "завершено без результата".into(),
        RowState::NoResult {
            next_step: Some(next),
        } => format!("без результата · дальше: {next}"),
        RowState::Done(result) => format!("✓ {result}"),
        RowState::Stopped => "остановлено".into(),
    }
}

fn commission_row<H: Host>(row: &tpl::Row, decision: bool, cx: &mut Context<H>) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    let prefix = if decision { "decision" } else { "row" };
    h_flex()
        .gap_2()
        .items_center()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .text_ellipsis()
                .child(row.title.clone()),
        )
        .child(
            div()
                .text_sm()
                .text_color(palette.text_muted)
                .child(row_state_text(&row.state)),
        )
        .when_some(row.thread_id.clone(), |view, thread| {
            view.child(
                Button::new(SharedString::from(format!(
                    "pult-{prefix}-open-{}",
                    row.operation_id
                )))
                .small()
                .outline()
                .label(if decision {
                    "Ответить"
                } else {
                    "Открыть"
                })
                .on_click(cx.listener(move |host: &mut H, _, _, cx| {
                    open_dashboard_thread(host, &thread, cx)
                })),
            )
        })
}

#[allow(clippy::too_many_arguments)]
fn section<H: Host>(
    id: &'static str,
    title: &'static str,
    rows: &[tpl::Row],
    open: usize,
    expanded: bool,
    field: fn(&mut State) -> &mut bool,
    cx: &mut Context<H>,
) -> gpui::Div {
    let label = format!(
        "{} {title} · {open} открыто · {} всего",
        if expanded { "▾" } else { "▸" },
        rows.len()
    );
    v_flex()
        .gap_1()
        .child(
            Button::new(id)
                .small()
                .ghost()
                .label(label)
                .on_click(cx.listener(move |host: &mut H, _, _, cx| {
                    let state = &mut host.navigation_mut().t3.dashboard.template;
                    let flag = field(state);
                    *flag = !*flag;
                    cx.notify();
                })),
        )
        .when(expanded, |view| {
            view.children(rows.iter().map(|row| commission_row::<H>(row, false, cx)))
        })
}

fn bugs_list<H: Host>(
    snapshot: &Snapshot,
    busy: bool,
    cx: &mut Context<H>,
) -> gpui::Stateful<gpui::Div> {
    let mut list = v_flex().id("pult-bugs-ideas-list").gap_1();
    let mut entries: Vec<_> = snapshot.entries.iter().collect();
    entries.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    for entry in entries {
        let research_op = format!("research-{}", entry.operation_id);
        let work_op = format!("work-{}", entry.operation_id);
        let researched = snapshot
            .research
            .iter()
            .any(|record| record.operation_id == research_op);
        let queued = snapshot
            .queue
            .iter()
            .any(|item| item.operation_id == work_op);
        let (research_entry, work_entry) = (entry.clone(), entry.clone());
        list = list.child(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .text_ellipsis()
                        .child(tpl::short_title(&entry.text)),
                )
                .child(
                    Button::new(SharedString::from(format!(
                        "pult-research-{}",
                        entry.operation_id
                    )))
                    .small()
                    .outline()
                    .disabled(busy || researched)
                    .label(if researched {
                        "Исследуется"
                    } else {
                        "Исследовать"
                    })
                    .on_click(cx.listener(move |host: &mut H, _, _, cx| {
                        research(host, &research_entry, cx)
                    })),
                )
                .child(
                    Button::new(SharedString::from(format!(
                        "pult-to-work-{}",
                        entry.operation_id
                    )))
                    .small()
                    .outline()
                    .disabled(busy || queued)
                    .label(if queued {
                        "В очереди"
                    } else {
                        "В работу"
                    })
                    .on_click(
                        cx.listener(move |host: &mut H, _, _, cx| to_work(host, &work_entry, cx)),
                    ),
                ),
        );
    }
    list
}

/// The heading of the Forgejo feedback block, with Launch's counts.
pub(super) fn feedback_header(feedback: &ProjectFeedback) -> String {
    let counts = &feedback.counts;
    format!(
        "Forgejo feedback · {} · bug {} · feature {} · разобрать {}",
        counts.total, counts.bug, counts.feature, counts.needs_triage
    )
}

/// The badges of one feedback row: source, type, status.
pub(super) fn feedback_badges(item: &intake::Item) -> [&'static str; 3] {
    [
        item.source.label(),
        item.category.label(),
        item.state_label(),
    ]
}

/// Launch's Forgejo feedback intake inside Bugs & Ideas: display only.
/// Nothing here writes, fetches or dispatches; a title opens its issue.
fn feedback_list<H: Host>(
    snapshot: &Snapshot,
    cx: &mut Context<H>,
) -> Option<gpui::Stateful<gpui::Div>> {
    let palette = okilum_shell_kit::brand::palette(cx);
    if let Some(error) = &snapshot.feedback_error {
        return Some(
            v_flex().id("pult-feedback-intake").child(
                div()
                    .text_xs()
                    .text_color(palette.text_muted)
                    .child(format!("Forgejo feedback недоступен · {error}")),
            ),
        );
    }
    let feedback = snapshot.feedback.as_ref()?;
    let badge = |text: &'static str| {
        div()
            .px_1()
            .rounded_sm()
            .border_1()
            .border_color(palette.border)
            .text_xs()
            .text_color(palette.text_muted)
            .child(text)
    };
    let mut list = v_flex().id("pult-feedback-intake").gap_1().child(
        div()
            .id("pult-feedback-header")
            .text_sm()
            .font_semibold()
            .child(feedback_header(feedback)),
    );
    for (index, item) in feedback.items.iter().enumerate() {
        let link = item.link().map(str::to_owned);
        let [source, category, status] = feedback_badges(item);
        let title = div()
            .id(SharedString::from(format!("pult-feedback-open-{index}")))
            .flex_1()
            .min_w_0()
            .text_sm()
            .text_ellipsis()
            .child(format!("{} · #{}", item.title, item.number))
            .when_some(link, |title, url| {
                title
                    .cursor_pointer()
                    .text_color(palette.accent)
                    .hover(|style| style.underline())
                    .on_click(move |_, _, cx| cx.open_url(&url))
            });
        list = list.child(
            h_flex()
                .id(SharedString::from(format!("pult-feedback-row-{index}")))
                .gap_2()
                .items_center()
                .child(badge(source))
                .child(badge(category))
                .child(badge(status))
                .child(title)
                .when_some(item.reason.clone(), |row, reason| {
                    row.child(div().text_xs().text_color(palette.text_muted).child(reason))
                }),
        );
    }
    Some(list)
}

// ---------------------------------------------------------------------------
// Composer
// ---------------------------------------------------------------------------

/// The project composer. It only reports the submitted text; the host
/// routes it with `route_enter`.
pub(super) struct Composer {
    input: Option<Entity<TextareaState>>,
    subscription: Option<Subscription>,
    /// Clear the field once it still holds exactly this delivered text.
    clear: Option<String>,
}

pub(super) struct Submit(pub String);

impl EventEmitter<Submit> for Composer {}

impl Composer {
    fn new() -> Self {
        Self {
            input: None,
            subscription: None,
            clear: None,
        }
    }

    fn delivered(&mut self, text: String, cx: &mut Context<Self>) {
        self.clear = Some(text);
        cx.notify();
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let input = match &self.input {
            Some(input) => input.clone(),
            None => {
                let input = cx.new(|cx| {
                    TextareaState::new(window, cx)
                        .auto_grow(1, 6)
                        .submit_on_enter(true)
                        .placeholder("Написать… Enter — отправить")
                });
                self.subscription =
                    Some(
                        cx.subscribe_in(&input, window, |_, input, event: &InputEvent, _, cx| {
                            if let InputEvent::PressEnter { shift: false, .. } = event {
                                let text = input.read(cx).value().to_string();
                                if !text.trim().is_empty() {
                                    cx.emit(Submit(text));
                                }
                            }
                        }),
                    );
                self.input = Some(input.clone());
                input
            }
        };
        if let Some(text) = self.clear.take() {
            if input.read(cx).value().as_str() == text {
                input.update(cx, |input, cx| input.set_value("", window, cx));
            }
        }
        div()
            .id("pult-template-composer")
            .w_full()
            .child(Textarea::new(&input))
    }
}

/// Mounts the composer once a templated project is shown.
pub(super) fn ensure_composer<H: Host>(host: &mut H, cx: &mut Context<H>) {
    if !active(host) || host.navigation().t3.dashboard.template.composer.is_some() {
        return;
    }
    let composer = cx.new(|_| Composer::new());
    let subscription = cx.subscribe(&composer, |host: &mut H, _, event: &Submit, cx| {
        submit(host, event.0.clone(), cx);
    });
    host.navigation_mut().t3.dashboard.template.composer = Some((composer, subscription));
    cx.notify();
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

/// The T3 calls the core needs, over the shared gateway. Creation is the
/// empty `t3_thread_launch` (no message, no run); a message carries the
/// caller's fixed client request id.
struct Gateway {
    gateway: Arc<dyn okilum_t3::ManagerGateway>,
    project: String,
}

impl tpl::SessionCreator for Gateway {
    fn scope(&self) -> anyhow::Result<String> {
        Ok(self.gateway.manager_operation_scope(None)?)
    }

    fn create_empty_session(
        &self,
        title: &str,
        request_id: &str,
        scope: &str,
    ) -> anyhow::Result<String> {
        Ok(self
            .gateway
            .create_empty_manager(None, &self.project, title, request_id, scope)?)
    }
}

impl tpl::SessionMessenger for Gateway {
    fn send(&self, thread_id: &str, text: &str, client_request_id: &str) -> anyhow::Result<()> {
        let receipt = self.gateway.send_message(&okilum_t3::OutgoingMessage {
            thread_id: thread_id.into(),
            text: text.into(),
            mode: okilum_t3::SendMode::Queue,
            client_request_id: client_request_id.into(),
        })?;
        anyhow::ensure!(
            receipt.thread_id == thread_id,
            "T3 acknowledged another session's message"
        );
        Ok(())
    }
}

struct Context3 {
    vault: PathBuf,
    state: PathBuf,
    origin: String,
    t3: Gateway,
    entry_id: String,
    template: tpl::Template,
    resolved: Vec<tpl::Resolved>,
}

/// Everything an action needs, or a notice why it cannot run. Linked
/// machines are not supported here yet: their sessions open in T3.
fn action_context<H: Host>(host: &H) -> Result<Context3, String> {
    let directory = &host.navigation().t3;
    let entry = directory.active_entry().ok_or("Проект не выбран")?;
    if entry.peer.is_some() {
        return Err("Проект на другом компьютере: откройте его сессии в T3".into());
    }
    let snapshot = directory
        .dashboard
        .template
        .snapshot()
        .ok_or("Шаблон проекта ещё загружается")?;
    let (Some((_, gateway)), Some(origin), Some(state)) = (
        directory.gateway.as_ref(),
        directory.origin.as_ref(),
        host.session_directory(),
    ) else {
        return Err("T3 не подключён".into());
    };
    Ok(Context3 {
        vault: host.vault_root().to_path_buf(),
        state: state.to_path_buf(),
        origin: origin.clone(),
        t3: Gateway {
            gateway: gateway.clone(),
            project: linked::raw_project_id(entry).to_owned(),
        },
        entry_id: entry.id.clone(),
        template: snapshot.template.clone(),
        resolved: snapshot.resolved.clone(),
    })
}

fn run<H: Host>(
    host: &mut H,
    work: impl FnOnce(Context3) -> Result<String, String> + Send + 'static,
    after: impl FnOnce(&mut H, bool, &mut Context<H>) + 'static,
    cx: &mut Context<H>,
) {
    let state = &host.navigation().t3.dashboard.template;
    if state.busy {
        return;
    }
    let context = match action_context(host) {
        Ok(context) => context,
        Err(notice) => {
            host.navigation_mut().t3.dashboard.template.notice = Some(notice);
            cx.notify();
            return;
        }
    };
    let entry_id = context.entry_id.clone();
    let vault = context.vault.clone();
    let template = &mut host.navigation_mut().t3.dashboard.template;
    template.busy = true;
    template.notice = None;
    cx.spawn(async move |host, cx| {
        let result = cx
            .background_executor()
            .spawn(async move { work(context) })
            .await;
        let _ = host.update(cx, |host, cx| {
            if host.vault_root() != vault {
                return;
            }
            let state = &mut host.navigation_mut().t3.dashboard.template;
            if state.key.as_ref().is_none_or(|(id, _)| *id != entry_id) {
                return;
            }
            state.busy = false;
            let ok = result.is_ok();
            state.notice = Some(result.unwrap_or_else(|error| error));
            after(host, ok, cx);
            sync(host, true, cx);
            cx.notify();
        });
    })
    .detach();
    cx.notify();
}

fn submit<H: Host>(host: &mut H, text: String, cx: &mut Context<H>) {
    let state = &host.navigation().t3.dashboard.template;
    let Some(snapshot) = state.snapshot() else {
        return;
    };
    let route = match tpl::route_enter(&snapshot.resolved, &state.view, &text) {
        Ok(route) => route,
        Err(error) => {
            host.navigation_mut().t3.dashboard.template.notice = Some(error.to_string());
            cx.notify();
            return;
        }
    };
    let operation = match &route {
        EnterRoute::SaveAndDiscuss { .. } => Some(
            state
                .pending_entry
                .as_ref()
                .filter(|(pending, _)| *pending == text)
                .map(|(_, op)| op.clone())
                .unwrap_or_else(|| format!("bug-{}", uuid::Uuid::new_v4())),
        ),
        EnterRoute::Send { .. } => None,
    };
    if let Some(op) = &operation {
        host.navigation_mut().t3.dashboard.template.pending_entry =
            Some((text.clone(), op.clone()));
    }
    let delivered = text.clone();
    run(
        host,
        move |context| deliver(context, route, operation, &text),
        move |host, ok, cx| {
            if !ok {
                return;
            }
            let state = &mut host.navigation_mut().t3.dashboard.template;
            state.pending_entry = None;
            if let Some((composer, _)) = &state.composer {
                // Clears only if the field still holds the delivered text.
                composer.update(cx, |composer, cx| composer.delivered(delivered, cx));
            }
        },
        cx,
    );
}

fn deliver(
    context: Context3,
    route: EnterRoute,
    operation: Option<String>,
    text: &str,
) -> Result<String, String> {
    let error = |error: anyhow::Error| format!("{error:#}");
    match route {
        EnterRoute::Send { role, thread_id } => {
            let environment =
                okilum_t3::Environment::new("dashboard", &context.origin).map_err(error)?;
            let journal =
                okilum_t3::chat::MessageJournal::new(&context.state, &environment, &thread_id);
            // A retained, unacknowledged message with this text is resent with
            // its original client request id instead of minting another.
            let record = match journal
                .records()
                .map_err(error)?
                .into_iter()
                .find(|record| record.receipt.is_none() && record.message.text == text)
            {
                Some(record) => record,
                None => journal.prepare(text).map_err(error)?,
            };
            journal.send(&*context.t3.gateway, &record).map_err(error)?;
            Ok(format!("Отправлено → {}", context.template.label(&role)))
        }
        EnterRoute::SaveAndDiscuss { thread_id } => {
            let store = tpl::BugsIdeas::open(&context.template, &context.state);
            let operation = operation.ok_or("missing operation id")?;
            let entry = store.save(&operation, text).map_err(error)?;
            store
                .discuss(&entry, &thread_id, &context.t3)
                .map_err(|e| format!("Сохранено; обсуждение не отправлено: {e:#}"))?;
            Ok("Сохранено в Bugs & Ideas и отправлено на обсуждение. Разработка не начата.".into())
        }
    }
}

fn research<H: Host>(host: &mut H, entry: &tpl::BugIdea, cx: &mut Context<H>) {
    let entry = entry.clone();
    run(
        host,
        move |context| {
            let journal = tpl::ResearchJournal::open(&context.template, &context.state);
            let record = journal
                .dispatch(
                    &format!("research-{}", entry.operation_id),
                    &format!(
                        "{} · исследование: {}",
                        context.template.display_name,
                        tpl::short_title(&entry.text)
                    ),
                    &entry.text,
                    &context.t3,
                )
                .map_err(|error| format!("{error:#}"))?;
            Ok(format!(
                "Исследование запущено в отдельной сессии {}",
                record.thread_id.unwrap_or_default()
            ))
        },
        |_, _, _| {},
        cx,
    );
}

fn to_work<H: Host>(host: &mut H, entry: &tpl::BugIdea, cx: &mut Context<H>) {
    let entry = entry.clone();
    let direction = match &host.navigation().t3.dashboard.template.view {
        View::Direction(id) => Some(id.clone()),
        _ => None,
    };
    run(
        host,
        move |context| {
            let parent = context
                .resolved
                .iter()
                .find(|resolved| resolved.role == Role::Manager)
                .and_then(|resolved| resolved.binding.thread_id())
                .map(str::to_owned);
            let source = format!("bugs-ideas:{}", entry.operation_id);
            let (_, created) = tpl::WorkQueue::in_vault(&context.vault)
                .enqueue(
                    &context.template,
                    &tpl::ToWork {
                        operation_id: &format!("work-{}", entry.operation_id),
                        direction: direction.as_deref(),
                        t3_project_id: &context.t3.project,
                        parent_thread_id: parent.as_deref(),
                        prompt: &entry.text,
                        source_ref: Some(&source),
                    },
                )
                .map_err(|error| format!("{error:#}"))?;
            Ok(if created {
                "Поставлено в очередь Launch".into()
            } else {
                "Уже в очереди Launch".into()
            })
        },
        |_, _, _| {},
        cx,
    );
}

fn create_missing<H: Host>(host: &mut H, cx: &mut Context<H>) {
    run(
        host,
        |context| {
            let resolved = tpl::ensure_bindings(&context.template, &context.state, &context.t3)
                .map_err(|error| format!("{error:#}"))?;
            let missing = resolved
                .iter()
                .filter(|resolved| !matches!(resolved.binding, Binding::Bound { .. }))
                .count();
            Ok(if missing == 0 {
                "Сессии привязаны".into()
            } else {
                format!("Привязано не всё: {missing} без сессии")
            })
        },
        |_, _, _| {},
        cx,
    );
}

/// The Manager the template resolved for this entry (manifest `[t3.manager]`
/// or the portfolio mapping's `manager_thread`, or this device's ledger),
/// with the T3 project the manifest says it lives in. It may be a thread of
/// another T3 project on the same environment (the OK Player Manager is).
/// `None` while the template is loading, for a project without a template,
/// and when no Manager is bound; `Some(Err)` for a visible conflict. Never
/// creates, wakes or sends anything.
pub(in crate::reader_project_navigation::t3_picker) fn manager_binding<'a>(
    directory: &'a Directory,
    entry: &T3Entry,
) -> Option<Result<(&'a str, Option<&'a str>), &'a str>> {
    let state = &directory.dashboard.template;
    if state.key.as_ref().is_none_or(|(id, _)| *id != entry.id) {
        return None;
    }
    let snapshot = state.snapshot()?;
    let resolved = snapshot
        .resolved
        .iter()
        .find(|resolved| resolved.role == Role::Manager)?;
    match &resolved.binding {
        Binding::Conflict(error) => Some(Err(error)),
        Binding::Bound { thread_id, source } => {
            let project = match source {
                tpl::Source::Manifest => snapshot
                    .template
                    .session(&Role::Manager)
                    .and_then(|session| session.t3_project_id.as_deref()),
                tpl::Source::Ledger => None,
            };
            Some(Ok((thread_id, project)))
        }
        Binding::Missing | Binding::Pending { .. } => None,
    }
}

/// The thread the right pane shows for the selected template entry (#3993):
/// the session bound to `Bugs & Ideas` or a direction, by stable ID only.
/// `None` for the Manager view, a project without a template, or an entry
/// whose session is the Manager's own (the Manager pane already shows it);
/// `Some(Err)` names why a bound entry cannot be shown. Never creates, wakes
/// or sends anything.
pub(in crate::reader_project_navigation::t3_picker) fn pane_thread<'a>(
    directory: &'a Directory,
    entry: &T3Entry,
) -> Option<Result<(String, &'a Thread), String>> {
    let state = &directory.dashboard.template;
    if state.key.as_ref().is_none_or(|(id, _)| *id != entry.id) {
        return None;
    }
    let snapshot = state.snapshot()?;
    let role = state.view.role();
    if role == Role::Manager {
        return None;
    }
    let label = snapshot.template.label(&role);
    let binding = snapshot
        .resolved
        .iter()
        .find(|resolved| resolved.role == role)
        .map(|resolved| &resolved.binding);
    let (thread_id, source) = match binding {
        Some(Binding::Bound { thread_id, source }) => (thread_id, source),
        Some(Binding::Conflict(error)) => {
            return Some(Err(format!("{label} · расхождение привязки · {error}")))
        }
        _ => return Some(Err(format!("{label} · сессия не привязана"))),
    };
    let manager = snapshot
        .resolved
        .iter()
        .find(|resolved| resolved.role == Role::Manager)
        .and_then(|resolved| match &resolved.binding {
            Binding::Bound { thread_id, .. } => Some(thread_id),
            _ => None,
        });
    if manager == Some(thread_id) {
        return None;
    }
    let project = match source {
        tpl::Source::Manifest => snapshot
            .template
            .session(&role)
            .and_then(|session| session.t3_project_id.as_deref()),
        tpl::Source::Ledger => None,
    };
    Some(match directory.thread_for(entry, thread_id) {
        Some(thread)
            if project.is_none_or(|project| project == thread.project_id)
                && thread.archived_at.is_none()
                && thread.deleted_at.is_none() =>
        {
            Ok((label, thread))
        }
        _ => Err(format!("{label} · сессия {thread_id} не найдена в T3")),
    })
}

/// Points the right pane at the selected entry's bound session, read only:
/// the conversation is streamed, no composer is mounted, and nothing is
/// created, woken or sent. Back on `Manager` the Manager pane returns.
pub(super) fn sync_pane<H: Host>(host: &mut H, cx: &mut Context<H>) {
    let target = {
        let directory = &host.navigation().t3;
        directory
            .active_entry()
            .and_then(|entry| pane_thread(directory, entry))
            .map(|target| target.map(|(label, thread)| (label, thread.clone())))
    };
    let current = host
        .navigation()
        .t3
        .dashboard
        .role_pane
        .as_ref()
        .map(|(chat, _)| chat.read(cx).thread_id.clone());
    match target {
        Some(Ok((label, thread))) => {
            if current.as_deref() == Some(thread.id.as_str()) {
                return;
            }
            let weak = cx.entity().downgrade();
            let chat = {
                let directory = &host.navigation().t3;
                cx.new(|cx| {
                    let mut chat = new_chat(thread, directory, true, weak, cx);
                    chat.set_header(label);
                    chat
                })
            };
            let observation = cx.observe(&chat, |_: &mut H, _, cx| cx.notify());
            host.navigation_mut().t3.dashboard.role_pane = Some((chat, observation));
            host.set_backlinks_panel_open(true);
        }
        Some(Err(error)) => {
            let dashboard = &mut host.navigation_mut().t3.dashboard;
            dashboard.role_pane = None;
            dashboard.template.notice = Some(error);
        }
        None => host.navigation_mut().t3.dashboard.role_pane = None,
    }
}

/// The template of the active entry is still being read: the Manager pane
/// waits instead of reporting «No manager thread».
pub(in crate::reader_project_navigation::t3_picker) fn loading(
    directory: &Directory,
    entry: &T3Entry,
) -> bool {
    let state = &directory.dashboard.template;
    state.key.as_ref().is_some_and(|(id, _)| *id == entry.id)
        && state.load.is_some()
        && state.snapshot.is_none()
}

/// The Manager pane never offers «Create manager thread» for a templated
/// project: its Manager is bound only through the manifest or mapping.
pub(super) fn blocks_manager_create<H: Host>(host: &H, entry: &T3Entry) -> bool {
    let directory = &host.navigation().t3;
    entry.vault_folder.as_deref() == Some(host.vault_root())
        || (directory
            .dashboard
            .template
            .key
            .as_ref()
            .is_some_and(|(id, _)| *id == entry.id)
            && directory.dashboard.template.snapshot().is_some())
}

#[cfg(test)]
mod tests {
    use super::super::test_host::{make_entry, make_thread, TestHost};
    use super::*;
    use ::core::prelude::v1::test;

    const MAPPING: &str = "projects:\n  ok-player:\n    title: OK Player\n    manager_thread: 'thread:synthetic-manager'\n    bugs_ideas_thread: 'mcp:launch:synthetic-bugs'\n    directions:\n      mac: {owner_thread: 'mcp:rot:synthetic-mac'}\n      linux: {owner_thread: 'thread:synthetic-manager'}\n";

    fn vault() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("ok-player/.okilum")).unwrap();
        std::fs::write(
            root.join("ok-player/.okilum/project.toml"),
            "project_id = \"00000000-0000-4000-8000-0000000000aa\"\nslug = \"ok-player\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("plain")).unwrap();
        std::fs::create_dir_all(root.join("state/dev/portfolio")).unwrap();
        std::fs::write(root.join(tpl::MAPPING_PATH), MAPPING).unwrap();
        std::fs::create_dir_all(root.join("state/dev/launch/ops")).unwrap();
        dir
    }

    fn setup<'a>(
        cx: &'a mut gpui::TestAppContext,
        root: &Path,
        state: &Path,
    ) -> (Entity<TestHost>, &'a mut gpui::VisualTestContext) {
        cx.update(reader_features::enable_test_modules);
        cx.update(crate::test_init);
        let (root, state) = (root.to_path_buf(), state.to_path_buf());
        let (view, cx) = cx.add_window_view(|window, _| {
            let mut host = TestHost::new(root.clone(), window.window_handle());
            host.state = Some(state.clone());
            let mut grove = make_entry(&root, "grove", "grove", "", None);
            grove.vault_folder = Some(root.clone());
            host.navigation.t3.entries = vec![
                grove,
                make_entry(&root, "okp", "okp", "ok-player", None),
                make_entry(&root, "plain", "plain", "plain", None),
            ];
            for thread in [
                make_thread("thread:synthetic-manager", "grove"),
                make_thread("mcp:rot:synthetic-mac", "okp"),
                make_thread("mcp:launch:synthetic-bugs", "okp"),
            ] {
                host.navigation.t3.threads.insert(thread.id.clone(), thread);
            }
            host
        });
        (view, cx)
    }

    fn open(view: &Entity<TestHost>, id: &str, cx: &mut gpui::VisualTestContext) {
        view.update(cx, |host, cx| {
            host.navigation.t3.active_id = Some(id.into());
            sync(host, false, cx);
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn pilot_project_shows_bindings_and_routes_enter(cx: &mut gpui::TestAppContext) {
        let vault = vault();
        let state = tempfile::tempdir().unwrap();
        let (view, cx) = setup(cx, vault.path(), state.path());
        open(&view, "okp", cx);
        view.update(cx, |host, cx| {
            assert!(active(host), "the pilot uses the template");
            let state = &host.navigation.t3.dashboard.template;
            let snapshot = state.snapshot().unwrap();
            let routes: Vec<_> = [
                View::Overview,
                View::Direction("linux".into()),
                View::Direction("mac".into()),
                View::BugsIdeas,
            ]
            .iter()
            .map(|view| tpl::route_enter(&snapshot.resolved, view, "x").unwrap())
            .collect();
            assert_eq!(
                routes,
                vec![
                    EnterRoute::Send {
                        role: Role::Manager,
                        thread_id: "thread:synthetic-manager".into()
                    },
                    EnterRoute::Send {
                        role: Role::Direction("linux".into()),
                        thread_id: "thread:synthetic-manager".into()
                    },
                    EnterRoute::Send {
                        role: Role::Direction("mac".into()),
                        thread_id: "mcp:rot:synthetic-mac".into()
                    },
                    EnterRoute::SaveAndDiscuss {
                        thread_id: "mcp:launch:synthetic-bugs".into()
                    },
                ]
            );
            assert_eq!(
                target_label(&snapshot.template, &View::Overview),
                "Enter: Manager"
            );
            assert_eq!(
                target_label(&snapshot.template, &View::Direction("mac".into())),
                "Enter: Mac owner"
            );
            assert!(state.composer.is_some(), "the composer is mounted");
            // No feedback intake file: nothing shown, no error.
            assert!(snapshot.feedback.is_none() && snapshot.feedback_error.is_none());
            // Every section starts collapsed.
            assert!(!state.research_open && !state.execution_open);
            let entry = host.navigation.t3.active_entry().unwrap().clone();
            assert!(blocks_manager_create(host, &entry));
            // An element outside a frame would retain the composer entity.
            let composer = host.navigation.t3.dashboard.template.composer.take();
            assert!(render(host, &entry, cx).is_some());
            host.navigation.t3.dashboard.template.composer = composer;
        });
        // Nothing was created, sent or queued by opening the project.
        assert!(!state.path().join("project-template").exists());
        assert!(!vault.path().join(tpl::QUEUE_DIR).exists());
    }

    /// #3993 on idunn: OK Player's `manager_thread` lives in another T3
    /// project (here the Grove one). The template card showed `Manager`, the
    /// right Manager pane said «No manager thread».
    #[gpui::test]
    async fn cross_project_manager_binding_reaches_the_manager_pane(cx: &mut gpui::TestAppContext) {
        let vault = vault();
        let state = tempfile::tempdir().unwrap();
        let (view, cx) = setup(cx, vault.path(), state.path());
        view.update(cx, |host, _| {
            let t3 = &mut host.navigation.t3;
            t3.portfolio = okilum_t3::projects::portfolio::Portfolio::load(vault.path());
            assert!(t3.portfolio.is_some(), "the synthetic portfolio loads");
            t3.portfolio_loaded = true;
        });
        open(&view, "okp", cx);
        view.update(cx, |host, _| {
            let directory = &host.navigation.t3;
            let entry = directory.active_entry().unwrap().clone();
            // The portfolio alone does not bind this T3 project: the goal's
            // folder is not its workspace.
            assert_eq!(directory.portfolio_manager(&entry), Ok(None));
            match directory.manager_for(&entry) {
                ManagerMatch::Found(thread) => {
                    assert_eq!(thread.id, "thread:synthetic-manager");
                    assert_eq!(thread.project_id, "grove", "another T3 project");
                }
                other => panic!("the cross-project Manager is not bound: {other:?}"),
            }
            let fallback = super::super::manager_fallback_info(directory, Some(&entry));
            assert_ne!(fallback.title, "No manager thread");
            assert!(blocks_manager_create(host, &entry));
        });
        // An archived Manager is reported missing by id, never replaced by
        // another thread.
        view.update(cx, |host, _| {
            let t3 = &mut host.navigation.t3;
            t3.threads
                .get_mut("thread:synthetic-manager")
                .unwrap()
                .archived_at = Some("2026-12-17T00:00:00Z".into());
            let entry = t3.active_entry().unwrap().clone();
            assert_eq!(
                t3.manager_for(&entry),
                ManagerMatch::Unavailable("thread:synthetic-manager")
            );
        });
        assert!(!state.path().join("project-template").exists());
        assert!(!vault.path().join(tpl::QUEUE_DIR).exists());
    }

    /// #3993 on idunn: selecting `Bugs & Ideas` left the Manager in the right
    /// pane. The pane now shows the bound session of the selected entry, read
    /// only, and returns to the Manager on `Manager`.
    #[gpui::test]
    async fn entry_tabs_show_the_bound_session_in_the_pane(cx: &mut gpui::TestAppContext) {
        let vault = vault();
        let state = tempfile::tempdir().unwrap();
        let (view, cx) = setup(cx, vault.path(), state.path());
        open(&view, "okp", cx);
        let pane = |host: &TestHost, cx: &App| {
            host.navigation
                .t3
                .dashboard
                .role_pane
                .as_ref()
                .map(|(chat, _)| {
                    let chat = chat.read(cx);
                    assert!(!chat.has_composer(), "the entry pane is read only");
                    chat.thread_id.clone()
                })
        };
        let select = |target: View, cx: &mut gpui::VisualTestContext| {
            view.update(cx, |host, cx| {
                host.navigation.t3.dashboard.template.view = target;
                sync_pane(host, cx);
            });
            cx.run_until_parked();
        };
        select(View::BugsIdeas, cx);
        view.update(cx, |host, cx| {
            assert_eq!(pane(host, cx).as_deref(), Some("mcp:launch:synthetic-bugs"));
            assert_eq!(host.navigation.t3.dashboard.template.notice, None);
        });
        select(View::Direction("mac".into()), cx);
        view.update(cx, |host, cx| {
            assert_eq!(pane(host, cx).as_deref(), Some("mcp:rot:synthetic-mac"));
        });
        // Linux is owned by the Manager itself: the Manager pane shows it.
        select(View::Direction("linux".into()), cx);
        view.update(cx, |host, cx| assert_eq!(pane(host, cx), None));
        select(View::BugsIdeas, cx);
        select(View::Overview, cx);
        view.update(cx, |host, cx| assert_eq!(pane(host, cx), None));
        // A bound session missing from T3 is named, never replaced.
        view.update(cx, |host, _| {
            host.navigation
                .t3
                .threads
                .remove("mcp:launch:synthetic-bugs");
        });
        select(View::BugsIdeas, cx);
        view.update(cx, |host, cx| {
            assert_eq!(pane(host, cx), None);
            assert_eq!(
                host.navigation.t3.dashboard.template.notice.as_deref(),
                Some("Bugs & Ideas · сессия mcp:launch:synthetic-bugs не найдена в T3")
            );
        });
        // Another project starts on its Manager again.
        select(View::Direction("mac".into()), cx);
        open(&view, "plain", cx);
        view.update(cx, |host, cx| assert_eq!(pane(host, cx), None));
        // Switching tabs created, sent and queued nothing.
        assert!(!state.path().join("project-template").exists());
        assert!(!vault.path().join(tpl::QUEUE_DIR).exists());
    }

    #[gpui::test]
    async fn enter_without_t3_neither_saves_nor_starts_work(cx: &mut gpui::TestAppContext) {
        let vault = vault();
        let state = tempfile::tempdir().unwrap();
        let (view, cx) = setup(cx, vault.path(), state.path());
        open(&view, "okp", cx);
        for target in [
            View::Overview,
            View::BugsIdeas,
            View::Direction("mac".into()),
        ] {
            view.update(cx, |host, cx| {
                host.navigation.t3.dashboard.template.view = target.clone();
                submit(host, "В работу: implement it now".into(), cx);
                let state = &host.navigation.t3.dashboard.template;
                assert_eq!(state.notice.as_deref(), Some("T3 не подключён"));
                assert!(!state.busy);
            });
            cx.run_until_parked();
        }
        assert!(
            !vault.path().join(tpl::QUEUE_DIR).exists(),
            "free text never queues work"
        );
        assert!(!state.path().join("project-template").exists());
    }

    const FEEDBACK: &str = r#"{"schema":"feedback-intake-state/v1","updated_at":"2026-12-17T11:00:00Z",
      "projects":{"ok-player":{"items":[
        {"instance":"forge.example.org","repo_id":7,"number":11,"issue_url":"https://forge.example.org/demo/player/issues/11","title":"Crash on resume","state":"open","source":"user","category":"bug","updated_at":"2026-12-17T10:00:00Z"},
        {"instance":"forge.example.org","repo_id":7,"number":12,"issue_url":"https://forge.example.org/demo/player/issues/12","title":"Dark theme","state":"open","source":"developer","category":"feature","updated_at":"2026-12-17T09:00:00Z"},
        {"instance":"forge.example.org","repo_id":7,"number":12,"issue_url":"https://forge.example.org/demo/player/issues/12","title":"Dark theme (old)","state":"open","source":"developer","category":"feature","updated_at":"2026-12-16T09:00:00Z"},
        {"instance":"forge.example.org","repo_id":7,"number":13,"issue_url":"https://forge.example.org/demo/player/issues/13","title":"Odd noise","state":"closed","source":"conflict","category":"needs_triage","reason":"labels disagree","updated_at":"2026-12-17T08:00:00Z"}]}}}"#;

    #[gpui::test]
    async fn bugs_ideas_shows_forgejo_feedback_read_only(cx: &mut gpui::TestAppContext) {
        let vault = vault();
        let path = vault.path().join(intake::STATE_PATH);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, FEEDBACK).unwrap();
        let state = tempfile::tempdir().unwrap();
        let (view, cx) = setup(cx, vault.path(), state.path());
        open(&view, "okp", cx);
        view.update(cx, |host, cx| {
            let snapshot = host.navigation.t3.dashboard.template.snapshot().unwrap();
            assert!(snapshot.feedback_error.is_none());
            let feedback = snapshot.feedback.as_ref().expect("feedback is loaded");
            assert_eq!(
                feedback_header(feedback),
                "Forgejo feedback · 3 · bug 1 · feature 1 · разобрать 1"
            );
            let rows: Vec<_> = feedback
                .items
                .iter()
                .map(|item| (item.title.as_str(), feedback_badges(item), item.link()))
                .collect();
            assert_eq!(
                rows,
                vec![
                    (
                        "Crash on resume",
                        ["user", "bug", "open"],
                        Some("https://forge.example.org/demo/player/issues/11")
                    ),
                    (
                        "Dark theme",
                        ["developer", "feature", "open"],
                        Some("https://forge.example.org/demo/player/issues/12")
                    ),
                    (
                        "Odd noise",
                        ["conflict", "разобрать", "closed"],
                        Some("https://forge.example.org/demo/player/issues/13")
                    ),
                ]
            );
            let entry = host.navigation.t3.active_entry().unwrap().clone();
            let composer = host.navigation.t3.dashboard.template.composer.take();
            host.navigation.t3.dashboard.template.view = View::BugsIdeas;
            assert!(render(host, &entry, cx).is_some());
            host.navigation.t3.dashboard.template.composer = composer;
        });
        // Display only: the intake folder holds exactly Launch's file, and
        // nothing was queued or created.
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), FEEDBACK);
        assert!(!vault.path().join(tpl::QUEUE_DIR).exists());
        assert!(!state.path().join("project-template").exists());
    }

    #[gpui::test]
    async fn invalid_feedback_file_does_not_hide_the_template(cx: &mut gpui::TestAppContext) {
        let vault = vault();
        let path = vault.path().join(intake::STATE_PATH);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{broken").unwrap();
        let state = tempfile::tempdir().unwrap();
        let (view, cx) = setup(cx, vault.path(), state.path());
        open(&view, "okp", cx);
        view.update(cx, |host, _| {
            assert!(active(host), "the template still loads");
            let snapshot = host.navigation.t3.dashboard.template.snapshot().unwrap();
            assert!(snapshot.feedback.is_none());
            assert!(snapshot.feedback_error.is_some());
        });
    }

    #[gpui::test]
    async fn plain_projects_and_grove_root_have_no_template(cx: &mut gpui::TestAppContext) {
        let vault = vault();
        let state = tempfile::tempdir().unwrap();
        let (view, cx) = setup(cx, vault.path(), state.path());
        open(&view, "plain", cx);
        view.update(cx, |host, cx| {
            assert!(!active(host), "no mass migration");
            let entry = host.navigation.t3.active_entry().unwrap().clone();
            assert!(!blocks_manager_create(host, &entry));
            assert!(render(host, &entry, cx).is_none());
        });
        open(&view, "grove", cx);
        view.update(cx, |host, cx| {
            assert!(!active(host), "the Grove root is a portfolio");
            let entry = host.navigation.t3.active_entry().unwrap().clone();
            assert!(render(host, &entry, cx).is_none());
            // The Grove root never offers «Create manager thread» and shows no
            // empty Manager pane.
            assert!(blocks_manager_create(host, &entry));
            host.navigation.section = Section::Reader;
            host.navigation.dashboard_visible = true;
            assert!(super::super::hides_t3_dashboard_manager(host));
        });
    }
}
