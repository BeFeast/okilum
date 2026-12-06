//! A shared Projects picker, mounted by the title-bar switcher or command palette.
//! It never activates a project or starts/contacts a manager on its own.
use gpui::{
    anchored, div, prelude::*, px, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, Global, IntoElement, KeyBinding, Pixels, Point, Render, ScrollHandle, Subscription,
    Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    tooltip::Tooltip,
    v_flex, ActiveTheme, Icon, IconName, Sizable,
};
use okilum_t3::projects::{
    picker::{
        Group, GroupKey, KindFilter, ManagerObservation, Order, PickerModel, Problem, Row, RowKey,
        RowStatus,
    },
    Discovery, Kind, Project,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub use okilum_t3::projects::picker;

gpui::actions!(
    projects_picker,
    [
        NextProject,
        PreviousProject,
        NextProjectPage,
        PreviousProjectPage,
        AcceptProject,
        DismissProjects
    ]
);
struct KeysInstalled;
impl Global for KeysInstalled {}
fn init(cx: &mut App) {
    if cx.has_global::<KeysInstalled>() {
        return;
    }
    cx.set_global(KeysInstalled);
    crate::project_avatar::init(cx);
    for context in ["ProjectsPicker > Input", "ProjectsPicker > ProjectList"] {
        let context = Some(context);
        cx.bind_keys([
            KeyBinding::new("down", NextProject, context),
            KeyBinding::new("up", PreviousProject, context),
            KeyBinding::new("pagedown", NextProjectPage, context),
            KeyBinding::new("pageup", PreviousProjectPage, context),
            KeyBinding::new("enter", AcceptProject, context),
            KeyBinding::new("escape", DismissProjects, context),
        ]);
    }
    cx.bind_keys([KeyBinding::new(
        "escape",
        DismissProjects,
        Some("ProjectsPicker"),
    )]);
}

/// The title-bar switcher outside a project (#1519).
pub const PROJECTS_ICON: &str = "icons/projects.svg";
pub const CODE_ICON: &str = "icons/project-code.svg";
pub const KNOWLEDGE_ICON: &str = "icons/project-knowledge.svg";
pub const HYBRID_ICON: &str = "icons/project-hybrid.svg";
/// After a project's name while its manager agent works.
pub const ACTIVITY_ICON: &str = "icons/activity.svg";
/// The file tree's density: rows of 13 px text, no second line.
const ROW_HEIGHT: f32 = 26.;
/// A T3 row has two lines: the name, then «repository · vault folder».
const T3_ROW_HEIGHT: f32 = 40.;
/// Wide enough for the two-line T3 rows and their status words (01.12 mockup).
const T3_POPOVER_WIDTH: f32 = 460.;
const ICON_SLOT: f32 = 16.;

/// The one picture in front of a project's name, here, in the title bar,
/// the sidebar header and the Manager panel (#1627): its avatar, the icon
/// T3 Code shows too.
pub fn project_icon(project: &Project, cx: &App) -> gpui::AnyElement {
    crate::project_avatar::project_avatar(project, ICON_SLOT, cx)
}

pub fn row_icon(row: &Row, cx: &App) -> gpui::AnyElement {
    if row.t3.is_none() {
        return project_icon(&row.project, cx);
    }
    t3_icon(&row.project, ICON_SLOT, cx)
}

pub fn t3_icon(project: &Project, size: f32, cx: &App) -> gpui::AnyElement {
    let appearance = &project.appearance;
    let avatar = okilum_t3::projects::icon::resolve(
        appearance.icon.as_ref(),
        appearance.logo.as_deref(),
        &project.name,
    );
    crate::project_avatar::render(&avatar, size, cx)
}

pub fn activity_badge(
    activity: &okilum_t3::projects::catalog::Activity,
    cx: &App,
) -> gpui::AnyElement {
    let theme = cx.theme();
    let color = if activity.failed > 0 {
        theme.danger
    } else if activity.waiting > 0 {
        theme.warning
    } else {
        theme.success
    };
    h_flex()
        .flex_none()
        .gap_1()
        .text_xs()
        .text_color(theme.muted_foreground)
        .when(activity.count() > 0, |badge| {
            badge
                .child(div().size(px(6.)).rounded_full().bg(color))
                .child(activity.count().to_string())
        })
        .into_any_element()
}

/// The row's live status at its right edge: a dot and what it means,
/// «running», «waiting for you» or «failed», with the count when above one.
pub fn t3_status(activity: &okilum_t3::projects::catalog::Activity, cx: &App) -> gpui::AnyElement {
    use okilum_t3::projects::catalog::State;
    let theme = cx.theme();
    let headline = activity.headline();
    let color = match headline {
        Some((State::Failed, _)) => theme.danger,
        Some((State::Waiting, _)) => theme.warning,
        _ => theme.success,
    };
    h_flex()
        .flex_none()
        .gap(px(6.))
        .text_size(px(12.))
        .text_color(theme.muted_foreground)
        .when_some(headline, |status, (state, count)| {
            status
                .child(div().size(px(7.)).rounded_full().bg(color))
                .child(if count > 1 {
                    format!("{} · {count}", state.label())
                } else {
                    state.label().to_owned()
                })
        })
        .into_any_element()
}

/// The project's kind, where a project is listed without its avatar (⌘K).
pub fn kind_icon(project: &Project) -> Icon {
    Icon::default().path(match project.kind {
        Kind::Code => CODE_ICON,
        Kind::Knowledge => KNOWLEDGE_ICON,
        Kind::Hybrid => HYBRID_ICON,
    })
}

/// A fixed 16 px slot, so names line up whether or not a picture is there.
pub fn icon_slot(icon: Option<Icon>) -> gpui::Div {
    avatar_slot(icon.map(|icon| icon.small()))
}

/// The same slot around any element, an avatar for one.
pub fn avatar_slot(picture: Option<impl IntoElement>) -> gpui::Div {
    h_flex()
        .size(px(ICON_SLOT))
        .flex_none()
        .justify_center()
        .children(picture)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presentation {
    /// Own search/filter controls; caller positions `mount` below the switcher.
    Popover,
    /// Palette owns search/focus. Feed `set_query` and route navigation methods.
    Embedded,
    /// The Projects section: own search/filter, left-aligned, fills its host.
    /// Esc only clears the search; there is nothing to dismiss.
    Page,
}
/// The host must revalidate and activate this project through its existing pipeline.
/// Fields: `(project, t3_project_id, optional_thread_id)`.
#[derive(Clone, Debug)]
pub struct Selected(pub Project, pub Option<String>, pub Option<String>);
/// Emitted by `record_opened` only after the host confirms successful activation.
#[derive(Clone, Debug)]
pub struct RecentsChanged(pub Vec<PathBuf>);
/// «Leave project» at the foot of the title-bar switcher (#1519). Shown only
/// in `Popover` while a project is active; the host leaves and dismisses.
#[derive(Clone, Debug)]
pub struct LeaveProject;
/// «Open in T3» at the foot of the title-bar switcher: the host opens the
/// active T3 project in the T3 desktop app.
#[derive(Clone, Debug)]
pub struct OpenInT3;
/// A right-click on a project's row: the host offers «Change icon…» at the
/// pointer (#1627).
#[derive(Clone, Debug)]
pub struct ProjectMenu(pub Project);
/// «+ New project…» at the foot of the list (#1475): the host asks for the
/// folder, starting with the one selected in the tree.
#[derive(Clone, Debug)]
pub struct NewProject;

pub enum ConnectionAction {
    RetryLocal,
    RetryLinked,
    Settings,
}

#[derive(Clone)]
enum Item {
    Header(Group),
    /// Boxed: a row carries its project, icon included (#1627).
    Project(Box<Row>),
    Problem(Problem),
}

pub struct ProjectsPicker {
    model: PickerModel,
    presentation: Presentation,
    input: Entity<InputState>,
    items: Vec<Item>,
    selected: Option<RowKey>,
    active: Option<PathBuf>,
    active_t3: Option<String>,
    scroll: ScrollHandle,
    list_focus: FocusHandle,
    focus_on_mount: bool,
    loading: bool,
    _input_subscription: Subscription,
}
impl EventEmitter<Selected> for ProjectsPicker {}
impl EventEmitter<RecentsChanged> for ProjectsPicker {}
impl EventEmitter<LeaveProject> for ProjectsPicker {}
impl EventEmitter<OpenInT3> for ProjectsPicker {}
impl EventEmitter<ProjectMenu> for ProjectsPicker {}
impl EventEmitter<NewProject> for ProjectsPicker {}
impl EventEmitter<ConnectionAction> for ProjectsPicker {}
impl EventEmitter<DismissEvent> for ProjectsPicker {}
impl Focusable for ProjectsPicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}

/// Window-coordinate anchor at the switcher's left/bottom edge; never centered.
pub fn mount(picker: Entity<ProjectsPicker>, origin: Point<Pixels>) -> impl IntoElement {
    anchored()
        .position(origin)
        .snap_to_window_with_margin(px(12.))
        .child(picker)
}

impl ProjectsPicker {
    pub fn new(
        model: PickerModel,
        presentation: Presentation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        init(cx);
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search projects…"));
        input.update(cx, |input, cx| {
            input.set_value(model.query().to_owned(), window, cx)
        });
        let subscription = cx.subscribe_in(&input, window, |this, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                let query = this.input.read(cx).value().to_string();
                if this.model.query() != query {
                    this.model.set_query(query);
                    this.rebuild(cx);
                }
            }
        });
        let mut picker = Self {
            model,
            presentation,
            input,
            items: Vec::new(),
            selected: None,
            active: None,
            active_t3: None,
            scroll: ScrollHandle::new(),
            list_focus: cx.focus_handle().tab_stop(true),
            focus_on_mount: presentation != Presentation::Embedded,
            loading: false,
            _input_subscription: subscription,
        };
        picker.rebuild(cx);
        picker
    }
    /// Read-only view for hosts and host-level tests.
    pub fn model(&self) -> &PickerModel {
        &self.model
    }
    pub fn set_query(
        &mut self,
        query: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let query = query.into();
        if self.model.query() == query && self.input.read(cx).value().as_str() == query {
            return;
        }
        self.model.set_query(query.clone());
        self.input
            .update(cx, |input, cx| input.set_value(query, window, cx));
        self.rebuild(cx);
    }
    pub fn set_order(&mut self, order: Order, cx: &mut Context<Self>) {
        if self.model.order() == order {
            return;
        }
        self.model.set_order(order);
        // Start at the first row in the new order, with no pending scroll to the old selection.
        self.selected = None;
        self.scroll = ScrollHandle::new();
        self.refresh(cx);
    }
    pub fn set_filter(&mut self, filter: KindFilter, cx: &mut Context<Self>) {
        self.model.set_filter(filter);
        self.rebuild(cx);
    }
    pub fn update_discovery(&mut self, discovery: Discovery, cx: &mut Context<Self>) {
        self.model.refresh(discovery);
        self.loading = false;
        self.refresh(cx);
    }
    pub fn update_t3(
        &mut self,
        entries: Vec<picker::T3Entry>,
        recent: Vec<String>,
        linked: Vec<picker::LinkedGroup>,
        error: Option<String>,
        loading: bool,
        cx: &mut Context<Self>,
    ) {
        self.model.refresh_t3(entries, recent, linked, error);
        self.loading = loading;
        self.refresh(cx);
    }

    pub fn set_active_t3(&mut self, active: Option<String>, cx: &mut Context<Self>) {
        self.active_t3 = active;
        cx.notify();
    }

    pub fn update_statuses(
        &mut self,
        observations: BTreeMap<PathBuf, ManagerObservation>,
        cx: &mut Context<Self>,
    ) {
        if !self.model.set_observations(observations) {
            return;
        }
        let mut changed = false;
        for item in &mut self.items {
            if let Item::Project(row) = item {
                if let Some(indicator) = self.model.manager_indicator(&row.project.folder) {
                    let detail = self.model.manager_detail(&row.project.folder);
                    changed |= row.manager != indicator || row.manager_detail != detail;
                    row.manager = indicator;
                    row.manager_detail = detail;
                }
            }
        }
        if changed {
            cx.notify();
        }
    }
    pub fn set_loading(&mut self, loading: bool, cx: &mut Context<Self>) {
        self.loading = loading;
        cx.notify();
    }
    pub fn set_active(&mut self, folder: Option<PathBuf>, cx: &mut Context<Self>) {
        self.active = folder;
        cx.notify();
    }
    /// Selection is a request, not proof of opening. The host calls this only
    /// after activation succeeds, then persists the emitted vault-scoped history.
    pub fn record_opened(&mut self, folder: &Path, cx: &mut Context<Self>) {
        if self.model.record_opened(folder) {
            cx.emit(RecentsChanged(self.model.recent().to_vec()));
            self.refresh(cx);
        }
    }
    /// After the user changed the search or filter:
    /// bring the selected row into view.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        self.rebuild_items();
        self.scroll_to_selection();
        cx.notify();
    }
    /// After the data changed underneath (T3 updates, discovery, recents):
    /// keep the user's scroll offset; only their own moves scroll (#3447).
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.rebuild_items();
        cx.notify();
    }
    fn rebuild_items(&mut self) {
        self.items.clear();
        for mut group in self.model.groups() {
            let rows = std::mem::take(&mut group.rows);
            let problems = std::mem::take(&mut group.problems);
            self.items.push(Item::Header(group));
            self.items
                .extend(rows.into_iter().map(|row| Item::Project(Box::new(row))));
            self.items.extend(problems.into_iter().map(Item::Problem));
        }
        if !self
            .items
            .iter()
            .any(|item| matches!(item, Item::Project(r) if Some(&r.key) == self.selected.as_ref()))
        {
            let old_id = self.selected.as_ref().and_then(|key| key.t3_id.as_ref());
            let old_thread = self
                .selected
                .as_ref()
                .and_then(|key| key.thread_id.as_ref());
            let keys = self.items.iter().filter_map(|item| match item {
                Item::Project(row) => Some(&row.key),
                _ => None,
            });
            self.selected = keys
                .clone()
                .find(|key| {
                    old_id.is_some()
                        && key.t3_id.as_ref() == old_id
                        && key.thread_id.as_ref() == old_thread
                })
                .or_else(|| keys.into_iter().next())
                .cloned();
        }
    }
    fn scroll_to_selection(&self) {
        if let Some(index) = self.items.iter().position(
            |item| matches!(item, Item::Project(r) if Some(&r.key) == self.selected.as_ref()),
        ) {
            // The first row of a section brings its header along, so the list
            // never opens with unlabelled rows at the top.
            let header = index
                .checked_sub(1)
                .filter(|above| matches!(self.items[*above], Item::Header(_)));
            self.scroll.scroll_to_item(header.unwrap_or(index));
        }
    }
    /// Palette adapters can route their Up/Down actions here without moving focus.
    pub fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let keys: Vec<_> = self
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Project(r) => Some(r.key.clone()),
                _ => None,
            })
            .collect();
        if keys.is_empty() {
            return;
        }
        let current = keys
            .iter()
            .position(|key| Some(key) == self.selected.as_ref())
            .unwrap_or(0);
        self.selected =
            Some(keys[current.saturating_add_signed(delta).min(keys.len() - 1)].clone());
        self.scroll_to_selection();
        cx.notify();
    }
    fn move_selection_page(&mut self, direction: isize, cx: &mut Context<Self>) {
        let row_height = if self.model.is_t3() {
            T3_ROW_HEIGHT
        } else {
            ROW_HEIGHT
        };
        let visible_rows = (self.scroll.bounds().size.height / px(row_height)) as isize;
        self.move_selection(direction * visible_rows.max(1), cx);
    }

    pub fn confirm(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(selected) = &self.selected else {
            return false;
        };
        let Some(row) = self.items.iter().find_map(|item| match item {
            Item::Project(row) if row.key == *selected => Some(row),
            _ => None,
        }) else {
            return false;
        };
        cx.emit(Selected(
            row.project.clone(),
            row.key.t3_id.clone(),
            row.key.thread_id.clone(),
        ));
        true
    }
    /// Esc clears an active search first, then dismisses the popover.
    pub fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.query().is_empty() {
            if self.presentation != Presentation::Page {
                cx.emit(DismissEvent);
            }
        } else {
            self.set_query(String::new(), window, cx);
        }
    }
    pub fn contains_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle(cx).contains_focused(window, cx)
            || self.list_focus.contains_focused(window, cx)
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }
    /// A section label, not a row: small caps-style text over a hairline.
    /// Domains carry their project count; sections never collapse.
    fn render_header(
        &self,
        group: &Group,
        index: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let name = if matches!(group.key, GroupKey::Priority(_)) {
            group.label.clone()
        } else {
            group.label.to_uppercase()
        };
        let t3 = self.model.is_t3();
        let label = if group.key == GroupKey::Recent || t3 {
            name
        } else {
            format!("{name} · {}", group.count)
        };
        let count = (t3 && group.unavailable.is_none()).then(|| group.count.to_string());
        let emphasize_label = t3 && self.model.order() == Order::Groups;
        div()
            .id(("project-section", index))
            .debug_selector(move || format!("project-section-{index}"))
            .w_full()
            .flex_none()
            .px_2()
            .pt(px(if index == 0 { 4. } else { 10. }))
            .pb(px(4.))
            .when(index > 0, |d| {
                d.mt_1().border_t_1().border_color(theme.border)
            })
            .text_size(px(12.))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(theme.muted_foreground)
            .truncate()
            .when_some(group.unavailable.clone(), |header, reason| {
                let reason = gpui::SharedString::from(reason);
                header.tooltip(move |window, cx| Tooltip::new(reason.clone()).build(window, cx))
            })
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when(emphasize_label, |d| d.text_color(theme.foreground))
                            .child(label),
                    )
                    .children(count.map(|count| {
                        div()
                            .flex_none()
                            .font_weight(gpui::FontWeight::NORMAL)
                            .child(count)
                    })),
            )
            .when_some(group.unavailable.clone(), |header, reason| {
                header
                    .child(
                        div()
                            .whitespace_normal()
                            .font_weight(gpui::FontWeight::NORMAL)
                            .child(reason),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new(("linked-retry", index))
                                    .label("Retry")
                                    .ghost()
                                    .small()
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(ConnectionAction::RetryLinked)
                                    })),
                            )
                            .child(
                                Button::new(("linked-settings", index))
                                    .label("Settings")
                                    .ghost()
                                    .small()
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(ConnectionAction::Settings)
                                    })),
                            ),
                    )
            })
    }
    /// ⚠ for a project.yaml problem, the activity glyph while the manager
    /// works; the tooltip says which. Nothing otherwise.
    fn render_status(status: RowStatus, index: usize, cx: &App) -> impl IntoElement {
        let theme = cx.theme();
        let (icon, color, tip) = match status {
            RowStatus::Active(tip) => (Icon::default().path(ACTIVITY_ICON), theme.success, tip),
            RowStatus::Problem(tip) => (Icon::new(IconName::TriangleAlert), theme.warning, tip),
        };
        let tip: gpui::SharedString = tip.into();
        div()
            .id(("project-status", index))
            .debug_selector(move || format!("project-status-{index}"))
            .flex_none()
            .child(icon.xsmall().text_color(color))
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
    }
    /// A T3 project (01.12 mockup): avatar, the name over a muted
    /// «repository · vault folder» line, the live status at the right edge.
    fn render_t3_row(
        &self,
        row: &Row,
        t3: &picker::T3Entry,
        index: usize,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let key = row.key.clone();
        let hovered_key = key.clone();
        let menu_project = row.project.clone();
        let linked = t3.peer.is_some();
        let theme = cx.theme();
        let selected = self.selected.as_ref() == Some(&row.key);
        let active = row.key.t3_id.is_some()
            && row.key.thread_id.is_none()
            && self.active_t3 == row.key.t3_id;
        let hover = theme.list_hover;
        let muted = theme.muted_foreground;
        let peer_label = t3.peer.as_ref().map(|peer| peer.label.as_str());
        let date = t3.peer.as_ref().and_then(|_| {
            row.matched_thread
                .as_ref()
                .and_then(|thread| thread.last_activity_at)
                .or(t3.activity.last_activity_at)
                .map(|date| date.format("%Y-%m-%d").to_string())
        });
        let detail = if let Some(thread) = &row.matched_thread {
            let title = format!("Thread: {}", thread.title);
            peer_label
                .into_iter()
                .chain(date.as_deref())
                .chain(Some(title.as_str()))
                .collect::<Vec<_>>()
                .join(" · ")
        } else {
            peer_label
                .into_iter()
                .chain(date.as_deref())
                .chain(t3.repository.iter().map(String::as_str))
                .chain(Some(row.location.as_str()))
                .collect::<Vec<_>>()
                .join(" · ")
        };
        h_flex()
            .id(("project-choice", index))
            .debug_selector(move || format!("project-choice-{index}"))
            .w_full()
            .min_w_0()
            .h(px(T3_ROW_HEIGHT))
            .flex_none()
            .px_2()
            .gap_2()
            .rounded(px(6.))
            .cursor_pointer()
            .when(selected, |r| r.bg(theme.list_active))
            .hover(move |r| r.bg(hover))
            .child(
                div()
                    .id(("project-icon", index))
                    .debug_selector(move || format!("project-icon-{index}"))
                    .flex_none()
                    .child(avatar_slot(Some(row_icon(row, cx)))),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .line_height(px(18.))
                            .child(row.project.name.clone()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .line_height(px(16.))
                            .text_color(muted)
                            .child(detail),
                    ),
            )
            .when(t3.archived_in_picker(), |row| {
                row.child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(muted)
                        .child("archived"),
                )
            })
            .child(t3_status(&t3.activity, cx))
            .when(active, |r| {
                r.child(Icon::new(IconName::Check).small().text_color(muted))
            })
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.selected.as_ref() != Some(&hovered_key) {
                    this.selected = Some(hovered_key.clone());
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = Some(key.clone());
                this.confirm(cx);
            }))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |_, _, _, cx| {
                    if !linked && !menu_project.folder.as_os_str().is_empty() {
                        cx.stop_propagation();
                        cx.emit(ProjectMenu(menu_project.clone()));
                    }
                }),
            )
            .into_any_element()
    }
    fn render_row(&self, row: &Row, index: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        if let Some(t3) = &row.t3 {
            return self.render_t3_row(row, t3, index, cx);
        }
        let key = row.key.clone();
        let hovered_key = key.clone();
        let menu_project = row.project.clone();
        let linked = row.t3.as_ref().is_some_and(|entry| entry.peer.is_some());
        let theme = cx.theme();
        let selected = self.selected.as_ref() == Some(&row.key);
        let active = match &row.key.t3_id {
            Some(id) => self.active_t3.as_ref() == Some(id),
            None => self.active.as_ref() == Some(&row.project.folder),
        };
        // The domain is already the section's name, except in Recent and
        // while searching, where rows from many domains meet.
        let show_domain =
            row.key.group == GroupKey::Recent || !self.model.query().trim().is_empty();
        let hover = theme.list_hover;
        let muted = theme.muted_foreground;
        let location = row.location.clone();
        let kind: gpui::SharedString = match row.project.kind {
            Kind::Code => "Code project",
            Kind::Knowledge => "Knowledge project",
            Kind::Hybrid => "Hybrid project",
        }
        .into();
        let avatar = row_icon(row, cx);
        h_flex()
            .id(("project-choice", index))
            .debug_selector(move || format!("project-choice-{index}"))
            .w_full()
            .min_w_0()
            .h(px(ROW_HEIGHT))
            .flex_none()
            .px_2()
            .gap_2()
            .rounded(px(6.))
            .cursor_pointer()
            .when(selected, |r| r.bg(theme.list_active))
            .hover(move |r| r.bg(hover))
            .child(
                div()
                    .id(("project-icon", index))
                    .debug_selector(move || format!("project-icon-{index}"))
                    .flex_none()
                    .text_color(muted)
                    .child(avatar_slot(Some(avatar)))
                    .tooltip(move |window, cx| Tooltip::new(kind.clone()).build(window, cx)),
            )
            .child(div().min_w_0().truncate().child(row.project.name.clone()))
            .children(
                row.status()
                    .map(|status| Self::render_status(status, index, cx)),
            )
            .when(show_domain && row.t3.is_none(), |r| {
                r.child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(muted)
                        .child(row.domain.clone()),
                )
            })
            .when_some(row.t3.as_ref(), |r, t3| {
                r.child(activity_badge(&t3.activity, cx))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(muted)
                            .child(t3.repository.clone().unwrap_or_default()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(muted)
                            .child(row.location.clone()),
                    )
            })
            .child(div().flex_1())
            .when(active, |r| {
                r.child(Icon::new(IconName::Check).small().text_color(muted))
            })
            .tooltip(move |window, cx| Tooltip::new(location.clone()).build(window, cx))
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.selected.as_ref() != Some(&hovered_key) {
                    this.selected = Some(hovered_key.clone());
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = Some(key.clone());
                this.confirm(cx);
            }))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |_, _, _, cx| {
                    if !linked && !menu_project.folder.as_os_str().is_empty() {
                        cx.stop_propagation();
                        cx.emit(ProjectMenu(menu_project.clone()));
                    }
                }),
            )
            .into_any_element()
    }
    /// A folder whose Project manifest cannot be read: a muted row with the
    /// same ⚠ after its name; the reason is in the tooltip.
    fn render_problem(&self, problem: &Problem, index: usize, cx: &App) -> impl IntoElement {
        let theme = cx.theme();
        h_flex()
            .id(("project-problem", index))
            .debug_selector(move || format!("project-problem-{index}"))
            .w_full()
            .min_w_0()
            .h(px(ROW_HEIGHT))
            .flex_none()
            .px_2()
            .gap_2()
            .text_color(theme.muted_foreground)
            .child(icon_slot(None))
            .child(div().min_w_0().truncate().child(problem.name.clone()))
            .child(Self::render_status(
                RowStatus::Problem(format!(
                    "Project configuration needs attention: {}",
                    problem.detail
                )),
                index,
                cx,
            ))
    }
    /// Groups / By activity, the same segmented control as the kind filter.
    fn render_order(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (track, thumb) = (theme.muted, theme.background);
        let (on, off) = (theme.foreground, theme.muted_foreground);
        let current = self.model.order();
        h_flex().w_full().child(
            h_flex()
                .id("project-order")
                .debug_selector(|| "project-order".into())
                .flex_none()
                .p(px(2.))
                .gap(px(2.))
                .rounded(px(7.))
                .bg(track)
                .children(Order::ALL.into_iter().enumerate().map(|(i, order)| {
                    let selected = current == order;
                    div()
                        .id(("project-order", i))
                        .debug_selector(move || format!("project-order-{i}"))
                        .h(px(22.))
                        .px_2()
                        .flex()
                        .items_center()
                        .rounded(px(5.))
                        .text_size(px(12.))
                        .cursor_pointer()
                        .text_color(if selected { on } else { off })
                        .when(selected, |d| {
                            d.bg(thumb)
                                .shadow_sm()
                                .font_weight(gpui::FontWeight::MEDIUM)
                        })
                        .when(!selected, |d| d.hover(move |d| d.text_color(on)))
                        .child(order.label())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.set_order(order, cx);
                            this.focus_input(window, cx);
                        }))
                })),
        )
    }
    /// All / Code / Knowledge / Hybrid as one compact segmented control.
    fn render_filter(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (track, thumb) = (theme.muted, theme.background);
        let (on, off) = (theme.foreground, theme.muted_foreground);
        let current = self.model.filter();
        h_flex().w_full().child(
            h_flex()
                .id("project-kind-filter")
                .debug_selector(|| "project-kind-filter".into())
                .flex_none()
                .p(px(2.))
                .gap(px(2.))
                .rounded(px(7.))
                .bg(track)
                .children(KindFilter::ALL.into_iter().enumerate().map(|(i, filter)| {
                    let selected = current == filter;
                    div()
                        .id(("project-kind", i))
                        .debug_selector(move || format!("project-kind-{i}"))
                        .h(px(22.))
                        .px_2()
                        .flex()
                        .items_center()
                        .rounded(px(5.))
                        .text_size(px(12.))
                        .cursor_pointer()
                        .text_color(if selected { on } else { off })
                        .when(selected, |d| {
                            d.bg(thumb)
                                .shadow_sm()
                                .font_weight(gpui::FontWeight::MEDIUM)
                        })
                        .when(!selected, |d| d.hover(move |d| d.text_color(on)))
                        .child(filter.label())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.set_filter(filter, cx);
                            this.focus_input(window, cx);
                        }))
                })),
        )
    }
}
impl Render for ProjectsPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.focus_on_mount) {
            let input = self.input.clone();
            window.defer(cx, move |window, cx| {
                input.update(cx, |input, cx| input.focus(window, cx))
            });
        }
        let theme = cx.theme();
        let surface = theme.popover;
        let foreground = theme.popover_foreground;
        let muted = theme.muted_foreground;
        let notice_background = theme.muted;
        let popover = self.presentation == Presentation::Popover;
        let page = self.presentation == Presentation::Page;
        let own_controls = popover || page;
        let mut content = v_flex()
            .id("projects-picker")
            .debug_selector(|| "projects-picker".into())
            .min_w_0()
            .text_size(px(13.))
            .text_color(foreground)
            .bg(surface)
            .gap_1()
            .key_context("ProjectsPicker")
            .when(popover, |d| {
                d.occlude()
                    .w(px(if self.model.is_t3() {
                        T3_POPOVER_WIDTH
                    } else {
                        400.
                    }))
                    .max_w(window.viewport_size().width - px(24.))
                    .p_2()
                    .rounded_lg()
                    .shadow_lg()
                    .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
            })
            .when(self.presentation == Presentation::Embedded, |d| d.w_full())
            .when(page, |d| d.size_full().max_w(px(760.)))
            .on_action(cx.listener(|this, _: &NextProject, _, cx| this.move_selection(1, cx)))
            .on_action(cx.listener(|this, _: &PreviousProject, _, cx| this.move_selection(-1, cx)))
            .on_action(
                cx.listener(|this, _: &NextProjectPage, _, cx| this.move_selection_page(1, cx)),
            )
            .on_action(
                cx.listener(|this, _: &PreviousProjectPage, _, cx| {
                    this.move_selection_page(-1, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &AcceptProject, window, cx| {
                if this.list_focus.is_focused(window)
                    || this.focus_handle(cx).contains_focused(window, cx)
                {
                    this.confirm(cx);
                } else {
                    // A linked-environment Retry or Settings button can own focus.
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &DismissProjects, window, cx| this.escape(window, cx)))
            .when(own_controls, |d| {
                d.child(
                    Input::new(&self.input)
                        .cleanable(true)
                        .prefix(Icon::new(IconName::Search).small()),
                )
            });
        if own_controls && !self.model.is_t3() {
            content = content.child(self.render_filter(cx));
        }
        if own_controls && self.model.is_t3() {
            content = content.child(self.render_order(cx));
        }
        if let Some(error) = self.model.connection_error() {
            content = content.child(
                v_flex()
                    .id("projects-connection-notice")
                    .px_2()
                    .py_1()
                    .gap_1()
                    .rounded(px(6.))
                    .bg(notice_background)
                    .text_xs()
                    .text_color(muted)
                    .child(
                        div()
                            .id("projects-connection-reason")
                            .whitespace_normal()
                            .child(format!("T3 unavailable · {error}"))
                            .tooltip({
                                let error = gpui::SharedString::from(error.to_owned());
                                move |window, cx| Tooltip::new(error.clone()).build(window, cx)
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("projects-connection-retry")
                                    .label("Retry")
                                    .ghost()
                                    .small()
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(ConnectionAction::RetryLocal)
                                    })),
                            )
                            .child(
                                Button::new("projects-connection-settings")
                                    .label("Settings")
                                    .ghost()
                                    .small()
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(ConnectionAction::Settings)
                                    })),
                            ),
                    ),
            );
        }
        let max_height = (window.viewport_size().height - px(160.))
            .max(px(100.))
            .min(px(520.));
        content = content.child(
            v_flex()
                .id("projects-picker-results")
                .debug_selector(|| "projects-picker-results".into())
                .track_scroll(&self.scroll)
                .track_focus(&self.list_focus)
                .key_context("ProjectList")
                .w_full()
                .when(page, |d| d.flex_1().min_h_0())
                .when(!page, |d| d.max_h(max_height))
                .overflow_y_scroll()
                .when(self.loading, |d| {
                    d.child(
                        div()
                            .px_2()
                            .py_2()
                            .text_color(muted)
                            .child("Loading projects…"),
                    )
                })
                .when(!self.loading && self.items.is_empty(), |d| {
                    d.child(
                        div()
                            .px_2()
                            .py_2()
                            .text_color(muted)
                            .child("No matching projects"),
                    )
                })
                .children(self.items.iter().enumerate().map(|(i, item)| match item {
                    Item::Header(group) => self.render_header(group, i, cx).into_any_element(),
                    Item::Project(row) => self.render_row(row, i, cx),
                    Item::Problem(problem) => {
                        self.render_problem(problem, i, cx).into_any_element()
                    }
                })),
        );
        if own_controls {
            // The list ends with «+ New project…» (#1475); the switcher's
            // menu also with Leave project (#1519).
            let leave = popover && (self.active.is_some() || self.active_t3.is_some());
            content = content.child(
                h_flex()
                    .w_full()
                    .pt_1()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("projects-picker-new")
                            .ghost()
                            .small()
                            .icon(IconName::Plus)
                            .label("New project…")
                            .debug_selector(|| "projects-picker-new".into())
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(NewProject))),
                    )
                    .when(leave, |d| {
                        d.child(
                            Button::new("projects-picker-leave")
                                .ghost()
                                .small()
                                .label("Leave project")
                                .debug_selector(|| "projects-picker-leave".into())
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(LeaveProject))),
                        )
                    })
                    .child(div().flex_1())
                    .when(
                        popover
                            && self.active_t3.as_deref().is_some_and(|id| {
                                !okilum_t3::projects::portfolio::is_folder_entry(id)
                            }),
                        |d| {
                            d.child(
                                Button::new("projects-picker-open-t3")
                                    .ghost()
                                    .small()
                                    .label("Open in T3 ↗")
                                    .debug_selector(|| "projects-picker-open-t3".into())
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(OpenInT3))),
                            )
                        },
                    )
                    .when(popover && self.active_t3.is_none(), |d| {
                        d.child(
                            div()
                                .px_2()
                                .text_size(px(12.))
                                .text_color(muted)
                                .child("↵ Open"),
                        )
                    }),
            );
        }
        content
    }
}

#[cfg(test)]
mod tests;
