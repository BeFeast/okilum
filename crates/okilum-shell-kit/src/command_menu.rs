//! A menu button with named groups and one search over all of them (#3107).
//! The caller describes the commands when the menu opens; this view owns the
//! search text, the open group and the selection.
use crate::prelude::*;
use gpui_component::{
    input::{Input, InputEvent, InputState},
    Icon, IconName,
};
use std::cell::Cell;

gpui::actions!(
    command_menu,
    [MenuNext, MenuPrevious, MenuLeft, MenuRight, MenuDismiss]
);

pub type Run = Rc<dyn Fn(&mut Window, &mut App)>;
pub type Build = Rc<dyn Fn(&mut Window, &mut App) -> Vec<Row>>;

#[derive(Clone)]
pub struct Command {
    /// The label inside its group: «Note…» under «New».
    label: SharedString,
    /// The label on its own, as search shows it: «New note…».
    full: SharedString,
    words: &'static str,
    action: Option<Rc<dyn Action>>,
    checked: bool,
    run: Run,
}

impl Command {
    pub fn new(
        label: impl Into<SharedString>,
        run: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        let label = label.into();
        Self {
            full: label.clone(),
            label,
            words: "",
            action: None,
            checked: false,
            run: Rc::new(run),
        }
    }

    pub fn action(label: impl Into<SharedString>, action: impl Action) -> Self {
        let action: Rc<dyn Action> = Rc::new(action);
        let dispatched = action.clone();
        Self {
            action: Some(action),
            ..Self::new(label, move |window, cx| {
                window.dispatch_action(dispatched.boxed_clone(), cx)
            })
        }
    }

    pub fn full(mut self, full: impl Into<SharedString>) -> Self {
        self.full = full.into();
        self
    }

    /// Other words people type for this command.
    pub fn words(mut self, words: &'static str) -> Self {
        self.words = words;
        self
    }

    /// Show the key of `action` without dispatching it.
    pub fn key_of(mut self, action: impl Action) -> Self {
        self.action = Some(Rc::new(action));
        self
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }
}

#[derive(Clone)]
pub enum Row {
    Command(Command),
    Group {
        label: &'static str,
        icon: Box<Icon>,
        rows: Vec<Row>,
    },
    Separator,
    Note(SharedString),
}

impl From<Command> for Row {
    fn from(command: Command) -> Self {
        Self::Command(command)
    }
}

impl Row {
    fn selectable(&self) -> bool {
        matches!(self, Self::Command(_) | Self::Group { .. })
    }
}

/// Commands whose name, group or alias has a word starting with every typed
/// word. Matches in the name come first.
fn find(rows: &[Row], query: &str) -> Vec<(Command, &'static str)> {
    let query = query.to_lowercase();
    let typed: Vec<_> = query.split_whitespace().collect();
    if typed.is_empty() {
        return Vec::new();
    }
    let has = |text: &str, word: &str| {
        text.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .any(|part| part.starts_with(word))
    };
    let mut found = Vec::new();
    for row in rows {
        match row {
            Row::Command(command) => found.push((command.clone(), "")),
            Row::Group { label, rows, .. } => {
                found.extend(rows.iter().filter_map(|row| match row {
                    Row::Command(command) => Some((command.clone(), *label)),
                    _ => None,
                }))
            }
            _ => {}
        }
    }
    found.retain(|(command, group)| {
        typed
            .iter()
            .all(|word| has(&command.full, word) || has(command.words, word) || has(group, word))
    });
    found.sort_by_key(|(command, _)| !typed.iter().all(|word| has(&command.full, word)));
    found
}

fn step(rows: &[Row], from: Option<usize>, delta: isize) -> Option<usize> {
    let count = rows.len() as isize;
    let start = from.map_or(if delta > 0 { -1 } else { count }, |index| index as isize);
    (1..=count)
        .map(|offset| (start + delta * offset).rem_euclid(count) as usize)
        .find(|index| rows[*index].selectable())
}

pub struct CommandMenu {
    id: &'static str,
    tooltip: &'static str,
    build: Build,
    /// `None` while the menu is closed.
    rows: Option<Vec<Row>>,
    input: Entity<InputState>,
    selected: Option<usize>,
    /// The open group and the selection inside it.
    group: Option<usize>,
    inner: Option<usize>,
    /// Where the open group's row is painted, so its panel starts beside it.
    group_top: Rc<Cell<Pixels>>,
    menu_top: Rc<Cell<Pixels>>,
    trigger: Rc<Cell<Bounds<Pixels>>>,
    previous_focus: Option<FocusHandle>,
    /// Replaced, not rewound, when the rows change: a new handle also drops a
    /// scroll request that has not been painted yet.
    scroll: ScrollHandle,
    group_scroll: ScrollHandle,
    /// Held while open: tooltips and hovers behind the menu stay quiet.
    layer: Option<gpui_base::DeferredPopover>,
    _input: Subscription,
}

struct KeysInstalled;
impl Global for KeysInstalled {}

/// Bind the menu's keys, once.
pub fn bind_keys(cx: &mut App) {
    if cx.has_global::<KeysInstalled>() {
        return;
    }
    cx.set_global(KeysInstalled);
    let context = Some("CommandMenu > Input");
    cx.bind_keys([
        gpui::key_binding("down", MenuNext, context),
        gpui::key_binding("up", MenuPrevious, context),
        gpui::key_binding("left", MenuLeft, context),
        gpui::key_binding("right", MenuRight, context),
        gpui::key_binding("escape", MenuDismiss, context),
    ]);
}

/// The «⋯» style button that opens the menu under its right edge.
#[derive(IntoElement)]
pub struct CommandMenuButton {
    id: &'static str,
    tooltip: &'static str,
    build: Build,
}

impl CommandMenuButton {
    pub fn new(
        id: &'static str,
        tooltip: &'static str,
        build: impl Fn(&mut Window, &mut App) -> Vec<Row> + 'static,
    ) -> Self {
        Self {
            id,
            tooltip,
            build: Rc::new(build),
        }
    }
}

impl RenderOnce for CommandMenuButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { id, tooltip, build } = self;
        let first = build.clone();
        let menu = window.use_keyed_state(id, cx, |window, cx| {
            CommandMenu::new(id, tooltip, first, window, cx)
        });
        // The commands belong to the current vault and window mode.
        menu.update(cx, |menu, _| menu.build = build);
        menu
    }
}

impl CommandMenu {
    fn new(
        id: &'static str,
        tooltip: &'static str,
        build: Build,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        bind_keys(cx);
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search commands"));
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.scroll = ScrollHandle::new();
                    this.selected = (!this.query(cx).is_empty()).then_some(0);
                    this.group = None;
                    this.inner = None;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.accept(window, cx),
                // Another control took the keyboard.
                InputEvent::Blur => this.close(false, window, cx),
                _ => {}
            },
        );
        Self {
            id,
            tooltip,
            build,
            rows: None,
            input,
            selected: None,
            group: None,
            inner: None,
            group_top: Rc::default(),
            menu_top: Rc::default(),
            trigger: Rc::default(),
            previous_focus: None,
            scroll: ScrollHandle::new(),
            group_scroll: ScrollHandle::new(),
            layer: None,
            _input: subscription,
        }
    }

    fn query(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_owned()
    }

    fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rows.is_some() {
            self.close(true, window, cx);
            return;
        }
        self.previous_focus = window.focused(cx);
        let build = self.build.clone();
        // Building reads the Reader, which can be mid-update here.
        let menu = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let rows = build(window, cx);
            let _ = menu.update(cx, |this, cx| {
                this.rows = Some(rows);
                this.scroll = ScrollHandle::new();
                gpui_base::GlobalState::init(cx);
                this.layer = Some(gpui_base::GlobalState::register_deferred_popover(cx));
                this.selected = None;
                this.group = None;
                this.inner = None;
                this.input.update(cx, |input, cx| {
                    input.set_value("", window, cx);
                    input.focus(window, cx);
                });
                cx.notify();
            });
        });
    }

    fn close(&mut self, restore_focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.rows.take().is_none() {
            return;
        }
        self.layer = None;
        let previous = self.previous_focus.take();
        if restore_focus {
            if let Some(previous) = previous {
                previous.focus(window, cx);
            }
        }
        cx.notify();
    }

    fn run(&mut self, command: &Command, window: &mut Window, cx: &mut Context<Self>) {
        let run = command.run.clone();
        // The command acts on what had the keyboard before the menu, as with
        // a native menu. Without that, it starts from the menu's own place.
        self.close(true, window, cx);
        // Commands may update the Reader that is drawing this menu.
        window.defer(cx, move |window, cx| run(window, cx));
    }

    fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rows) = self.rows.clone() else {
            return;
        };
        let query = self.query(cx);
        if !query.is_empty() {
            let found = find(&rows, &query);
            let index = self
                .selected
                .unwrap_or(0)
                .min(found.len().saturating_sub(1));
            if let Some((command, _)) = found.get(index) {
                self.run(command, window, cx);
            }
            return;
        }
        if let (Some(Row::Group { rows, .. }), Some(inner)) =
            (self.group.and_then(|index| rows.get(index)), self.inner)
        {
            if let Some(Row::Command(command)) = rows.get(inner) {
                self.run(command, window, cx);
            }
            return;
        }
        match self.selected.and_then(|index| rows.get(index)) {
            Some(Row::Command(command)) => self.run(command, window, cx),
            Some(Row::Group { .. }) => self.enter_group(cx),
            _ => {}
        }
    }

    fn enter_group(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.selected else { return };
        if let Some(Row::Group { rows, .. }) = self.rows.as_ref().and_then(|rows| rows.get(index)) {
            self.inner = step(rows, None, 1);
            self.group_scroll = ScrollHandle::new();
            self.group = Some(index);
            cx.notify();
        }
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(rows) = &self.rows else { return };
        let query = self.query(cx);
        if !query.is_empty() {
            let count = find(rows, &query).len();
            if count > 0 {
                let from = self.selected.unwrap_or(0).min(count - 1) as isize;
                self.selected = Some((from + delta).rem_euclid(count as isize) as usize);
            }
        } else if let (Some(Row::Group { rows, .. }), Some(_)) =
            (self.group.and_then(|index| rows.get(index)), self.inner)
        {
            self.inner = step(rows, self.inner, delta);
            if let Some(index) = self.inner {
                self.group_scroll.scroll_to_item(index);
            }
            cx.notify();
            return;
        } else {
            self.selected = step(rows, self.selected, delta);
            self.group = self
                .selected
                .filter(|index| matches!(rows[*index], Row::Group { .. }));
        }
        if let Some(index) = self.selected {
            self.scroll.scroll_to_item(index);
        }
        cx.notify();
    }

    /// Left and right move between the menu and an open group. While text is
    /// typed they belong to the text cursor.
    fn move_across(&mut self, cx: &mut Context<Self>) {
        if !self.query(cx).is_empty() {
            cx.propagate();
        } else if self.inner.take().is_some() {
            cx.notify();
        } else {
            self.enter_group(cx);
        }
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.query(cx).is_empty() {
            self.input
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.selected = None;
            cx.notify();
        } else if self.inner.take().is_some() {
            cx.notify();
        } else {
            self.close(true, window, cx);
        }
    }

    fn panel(&self, id: SharedString, width: f32, cx: &App) -> Stateful<Div> {
        let theme = cx.theme();
        let selector = id.clone();
        v_flex()
            .id(id)
            .debug_selector(move || selector.to_string())
            .w(px(width))
            .flex_none()
            .p_1()
            .rounded(px(10.))
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .text_size(px(13.))
            .border_1()
            .border_color(theme.border)
            .shadow_lg()
            // A press between rows keeps the menu open.
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
    }

    fn face(
        &self,
        id: String,
        label: SharedString,
        leading: Option<Icon>,
        selected: bool,
        cx: &App,
    ) -> Stateful<Div> {
        let muted = brand::palette(cx).text_muted;
        let selector = id.clone();
        h_flex()
            .id(SharedString::from(id))
            .debug_selector(move || selector.clone())
            .w_full()
            .min_w_0()
            .h(px(27.))
            .flex_none()
            .px_2()
            .gap_2()
            .rounded(px(6.))
            .cursor_pointer()
            .when(selected, |row| row.bg(brand::palette(cx).selected))
            .child(
                div()
                    .w(px(16.))
                    .flex_none()
                    .text_color(muted)
                    .children(leading.map(|icon| icon.small())),
            )
            .child(div().flex_1().min_w_0().truncate().child(label))
    }

    fn command_row(
        &self,
        id: String,
        command: &Command,
        group: Option<&'static str>,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let muted = brand::palette(cx).text_muted;
        let leading = command.checked.then(|| Icon::new(IconName::Check));
        let label = match group {
            Some(_) => command.full.clone(),
            None => command.label.clone(),
        };
        let key = command
            .action
            .as_ref()
            .and_then(|action| crate::command_menu::shortcut(action.as_ref(), cx));
        let command = command.clone();
        self.face(id, label, leading, selected, cx)
            .children(
                group
                    .filter(|group| !group.is_empty())
                    .map(|group| div().flex_none().text_color(muted).text_xs().child(group)),
            )
            .children(key.map(|key| div().flex_none().text_color(muted).text_xs().child(key)))
            .on_click(cx.listener(move |this, _, window, cx| this.run(&command, window, cx)))
    }

    fn separator(cx: &App) -> Div {
        div()
            .h(px(1.))
            .flex_none()
            .my_1()
            .bg(brand::palette(cx).border_subtle)
    }

    fn note(text: &SharedString, cx: &App) -> Div {
        div()
            .px_2()
            .py_1()
            .flex_none()
            .text_color(brand::palette(cx).text_muted)
            .child(text.clone())
    }

    fn render_open(
        &self,
        rows: &[Row],
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = self.id;
        let query = self.query(cx);
        let searching = !query.is_empty();
        let height = (window.viewport_size().height - px(80.)).max(px(120.));
        // The search field stays in place while the rows scroll.
        let mut list = v_flex()
            .id("rows")
            .w_full()
            .max_h(height - px(40.))
            .track_scroll(&self.scroll)
            .overflow_y_scroll();
        if searching {
            let found = find(rows, &query);
            let selected = self
                .selected
                .unwrap_or(0)
                .min(found.len().saturating_sub(1));
            if found.is_empty() {
                list = list.child(Self::note(
                    &format!("No commands match “{query}”.").into(),
                    cx,
                ));
            }
            for (index, (command, group)) in found.iter().enumerate() {
                list = list.child(
                    self.command_row(
                        format!("{id}-result-{index}"),
                        command,
                        Some(group),
                        index == selected,
                        cx,
                    )
                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                        if this.selected != Some(index) {
                            this.selected = Some(index);
                            cx.notify();
                        }
                    })),
                );
            }
        } else {
            for (index, row) in rows.iter().enumerate() {
                let selected = self.selected == Some(index);
                let hover = cx.listener(move |this, _: &MouseMoveEvent, _, cx| {
                    let group = this
                        .rows
                        .as_ref()
                        .is_some_and(|rows| matches!(rows[index], Row::Group { .. }))
                        .then_some(index);
                    if this.selected != Some(index) || this.group != group {
                        if this.group != group {
                            this.group_scroll = ScrollHandle::new();
                        }
                        this.selected = Some(index);
                        this.group = group;
                        this.inner = None;
                        cx.notify();
                    }
                });
                list = match row {
                    Row::Command(command) => list.child(
                        self.command_row(format!("{id}-item-{index}"), command, None, selected, cx)
                            .on_mouse_move(hover),
                    ),
                    Row::Group { label, icon, .. } => {
                        let open = self.group == Some(index);
                        let top = self.group_top.clone();
                        list.child(
                            self.face(
                                format!("{id}-group-{label}"),
                                (*label).into(),
                                Some((**icon).clone()),
                                selected || open,
                                cx,
                            )
                            .relative()
                            .child(
                                Icon::new(IconName::ChevronRight)
                                    .small()
                                    .text_color(brand::palette(cx).text_muted),
                            )
                            .when(open, |row| {
                                row.child(
                                    canvas(
                                        move |bounds, window, _| {
                                            if top.replace(bounds.top()) != bounds.top() {
                                                window.request_animation_frame();
                                            }
                                        },
                                        |_, _, _, _| {},
                                    )
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .size_full(),
                                )
                            })
                            .on_mouse_move(hover)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.selected = Some(index);
                                    this.group = Some(index);
                                    cx.notify();
                                },
                            )),
                        )
                    }
                    Row::Separator => list.child(Self::separator(cx)),
                    Row::Note(text) => list.child(Self::note(text, cx)),
                };
            }
        }
        let menu_top = self.menu_top.clone();
        let main = self
            .panel(id_of(id, "menu"), if searching { 330. } else { 256. }, cx)
            .child(
                div()
                    .relative()
                    .flex_none()
                    .pb_1()
                    .debug_selector(move || format!("{id}-search"))
                    .child(
                        Input::new(&self.input)
                            .small()
                            .prefix(Icon::new(IconName::Search).small()),
                    )
                    .child(
                        canvas(
                            move |bounds, _, _| menu_top.set(bounds.top()),
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    ),
            )
            .child(list);
        let group = (!searching)
            .then(|| self.group.and_then(|index| rows.get(index)))
            .flatten()
            .and_then(|row| match row {
                Row::Group { label, rows, .. } => Some((*label, rows)),
                _ => None,
            })
            .map(|(label, rows)| {
                // Beside its row, but moved up when it would leave the window.
                let top = (self.group_top.get() - self.menu_top.get())
                    .min(height - group_height(rows).min(height))
                    .max(px(0.));
                let mut panel = self
                    .panel(id_of(id, label), 236., cx)
                    .max_h(height)
                    .track_scroll(&self.group_scroll)
                    .overflow_y_scroll()
                    .mt(top);
                for (index, row) in rows.iter().enumerate() {
                    panel = match row {
                        Row::Command(command) => panel.child(
                            self.command_row(
                                format!("{id}-{label}-{index}"),
                                command,
                                None,
                                self.inner == Some(index),
                                cx,
                            )
                            .on_mouse_move(cx.listener(
                                move |this, _, _, cx| {
                                    if this.inner != Some(index) {
                                        this.inner = Some(index);
                                        cx.notify();
                                    }
                                },
                            )),
                        ),
                        Row::Separator => panel.child(Self::separator(cx)),
                        Row::Note(text) => panel.child(Self::note(text, cx)),
                        // One level is enough; deeper groups are not used.
                        Row::Group { .. } => panel,
                    };
                }
                panel
            });
        let trigger = self.trigger.clone();
        h_flex()
            .key_context("CommandMenu")
            .items_start()
            .gap_1()
            // Beside the group panel nothing is drawn: a press there is outside.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.close(true, window, cx)),
            )
            .on_mouse_down_out(
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    // A press on the button is the button's own click.
                    if !trigger.get().contains(&event.position) {
                        this.close(true, window, cx);
                    }
                }),
            )
            .on_action(cx.listener(|this, _: &MenuNext, _, cx| this.move_selection(1, cx)))
            .on_action(cx.listener(|this, _: &MenuPrevious, _, cx| this.move_selection(-1, cx)))
            .on_action(cx.listener(|this, _: &MenuLeft, _, cx| this.move_across(cx)))
            .on_action(cx.listener(|this, _: &MenuRight, _, cx| this.move_across(cx)))
            .on_action(cx.listener(|this, _: &MenuDismiss, window, cx| this.dismiss(window, cx)))
            .children(group)
            .child(main)
    }
}

/// The painted height of a group panel, never less than the real one.
fn group_height(rows: &[Row]) -> Pixels {
    let rows: f32 = rows
        .iter()
        .map(|row| match row {
            Row::Separator => 9.,
            Row::Note(_) => 32.,
            _ => 27.,
        })
        .sum();
    px(rows + 10.)
}

fn id_of(id: &str, part: &str) -> SharedString {
    format!("{id}-{part}").into()
}

/// The bound key of `action`, written as on this system. Of several bindings
/// it names the native one (⌘ on a Mac) spelled with its plain key.
fn shortcut(action: &dyn Action, cx: &App) -> Option<SharedString> {
    let bindings = cx.key_bindings();
    let keymap = bindings.borrow();
    let text = keymap
        .bindings_for_action(action)
        .enumerate()
        .max_by_key(|(order, binding)| {
            let keys = binding.keystrokes();
            let native =
                !cfg!(target_os = "macos") || keys.iter().any(|key| key.inner().modifiers.platform);
            let plain = !keys
                .iter()
                .any(|key| "<>?:\"{}|+_~!@#$%^&*()".contains(key.inner().key.as_str()));
            (native, plain, *order)
        })
        .map(|(_, binding)| {
            binding
                .keystrokes()
                .iter()
                .map(|key| gpui_component::kbd::Kbd::format(key.inner()))
                .collect::<Vec<_>>()
                .join(" ")
        })?;
    Some(text.into())
}

impl Render for CommandMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let id = self.id;
        let button =
            crate::reader_chrome::reader_icon_button(id, IconName::Ellipsis, self.tooltip, cx)
                .debug_selector(move || id.into())
                .selected(self.rows.is_some())
                .on_click(cx.listener(|this, _, window, cx| this.toggle(window, cx)));
        let trigger = self.trigger.clone();
        let popup = gpui_base::Popup::new(id_of(id, "popup"), button)
            .anchor(Anchor::TopRight)
            .offset(px(4.))
            .on_position(move |_, bounds| trigger.set(bounds));
        match self.rows.clone() {
            Some(rows) => popup.content(self.render_open(&rows, window, cx)),
            None => popup,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn rows() -> Vec<Row> {
        let command = |label: &'static str| Command::new(label, |_, _| {});
        vec![
            Row::Separator,
            Row::Group {
                label: "New",
                icon: Box::new(Icon::new(IconName::Plus)),
                rows: vec![
                    command("Note…").full("New note…").words("create").into(),
                    Row::Separator,
                    command("Window").full("New window").into(),
                ],
            },
            Row::Note("Nothing to run".into()),
            command("Settings…").words("preferences note").into(),
        ]
    }

    #[test]
    fn issue3107_search_covers_groups_and_aliases_names_first() {
        let names = |query: &str| {
            find(&rows(), query)
                .into_iter()
                .map(|(command, group)| (command.full.to_string(), group))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names("note"),
            [("New note…".into(), "New"), ("Settings…".into(), "")]
        );
        assert_eq!(names("create"), [("New note…".to_string(), "New")]);
        assert_eq!(names("new").len(), 2, "a group name finds its commands");
        assert!(names("nothing").is_empty(), "notes are not commands");
        assert!(names("").is_empty());
    }

    #[test]
    fn issue3107_arrows_skip_separators_and_notes_and_wrap() {
        let rows = rows();
        assert_eq!(step(&rows, None, 1), Some(1));
        assert_eq!(step(&rows, Some(1), 1), Some(3));
        assert_eq!(step(&rows, Some(3), 1), Some(1));
        assert_eq!(step(&rows, None, -1), Some(3));
        assert_eq!(step(&[Row::Separator], None, 1), None);
    }
}
